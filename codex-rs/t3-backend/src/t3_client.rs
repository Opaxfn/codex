//! Client for the T3 server's WebSocket RPC protocol.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;

use anyhow::Context;
use futures::SinkExt;
use futures::StreamExt;
use serde_json::Value;
use serde_json::json;
use tokio::sync::mpsc;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

use crate::environments::Environment;

const ORCHESTRATION_PROTOCOL: &str = "2";
const PING_INTERVAL: Duration = Duration::from_secs(5);
const SILENCE_LIMIT: Duration = Duration::from_secs(20);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const CALL_TIMEOUT: Duration = Duration::from_secs(30);

enum Command {
    Request {
        id: u64,
        tag: &'static str,
        payload: Value,
        reply: mpsc::UnboundedSender<Reply>,
    },
    Interrupt(u64),
}

pub enum Reply {
    Values(Vec<Value>),
    Done(Result<Value, String>),
}

/// A live request. Dropping it cancels the request on the server.
pub struct Subscription {
    id: u64,
    commands: mpsc::UnboundedSender<Command>,
    replies: mpsc::UnboundedReceiver<Reply>,
}

impl Subscription {
    /// Returns `None` when the socket was lost before the request finished.
    pub async fn next(&mut self) -> Option<Reply> {
        self.replies.recv().await
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        let _ = self.commands.send(Command::Interrupt(self.id));
    }
}

#[derive(Clone)]
pub struct T3Client {
    commands: mpsc::UnboundedSender<Command>,
    next_id: Arc<AtomicU64>,
}

type Pending = HashMap<u64, mpsc::UnboundedSender<Reply>>;
type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

impl T3Client {
    pub async fn connect(environment: Environment) -> anyhow::Result<Self> {
        let socket = open(&environment).await?;
        let (commands, receiver) = mpsc::unbounded_channel();
        tokio::spawn(run(environment, socket, receiver));
        Ok(Self {
            commands,
            next_id: Arc::new(AtomicU64::new(1)),
        })
    }

    pub fn subscribe(&self, tag: &'static str, payload: Value) -> Subscription {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (reply, replies) = mpsc::unbounded_channel();
        let _ = self.commands.send(Command::Request {
            id,
            tag,
            payload,
            reply,
        });
        Subscription {
            id,
            commands: self.commands.clone(),
            replies,
        }
    }

    pub async fn call(&self, tag: &'static str, payload: Value) -> anyhow::Result<Value> {
        let mut subscription = self.subscribe(tag, payload);
        let finished = async {
            while let Some(reply) = subscription.next().await {
                if let Reply::Done(result) = reply {
                    return result.map_err(|error| anyhow::anyhow!("{tag}: {error}"));
                }
            }
            // The command may have been applied, so it is never replayed.
            anyhow::bail!("{tag}: connection to T3 was lost")
        };
        tokio::time::timeout(CALL_TIMEOUT, finished)
            .await
            .with_context(|| format!("{tag}: timed out"))?
    }

    /// Sends one orchestration command.
    pub async fn dispatch(&self, mut command: Value) -> anyhow::Result<()> {
        command["commandId"] = json!(uuid::Uuid::new_v4().to_string());
        self.call("orchestration.dispatchCommand", command).await?;
        Ok(())
    }

    /// Reads the first item of `kind` from a stream, then cancels it.
    pub async fn first(
        &self,
        tag: &'static str,
        payload: Value,
        kind: &str,
    ) -> anyhow::Result<Value> {
        let mut subscription = self.subscribe(tag, payload);
        let found = async {
            while let Some(reply) = subscription.next().await {
                match reply {
                    Reply::Values(values) => {
                        if let Some(value) = values.into_iter().find(|v| v["kind"] == kind) {
                            return Ok(value);
                        }
                    }
                    Reply::Done(Err(error)) => anyhow::bail!("{tag}: {error}"),
                    Reply::Done(Ok(_)) => break,
                }
            }
            anyhow::bail!("{tag}: stream ended early")
        };
        tokio::time::timeout(CALL_TIMEOUT, found)
            .await
            .with_context(|| format!("{tag}: timed out"))?
    }
}

async fn open(environment: &Environment) -> anyhow::Result<Socket> {
    // Only reuse a pairing for the same machine. Never send a saved bearer to a discovered URL.
    if environment.cloud
        && let Ok(local) = crate::Environments::load()
        && let Some(paired) = local
            .environments
            .values()
            .find(|item| item.environment_id == environment.environment_id)
        && let Ok(Ok(socket)) =
            tokio::time::timeout(Duration::from_secs(3), open_route(paired)).await
    {
        return Ok(socket);
    }
    open_route(environment).await
}

async fn open_route(environment: &Environment) -> anyhow::Result<Socket> {
    codex_utils_rustls_provider::ensure_rustls_crypto_provider();
    let mut url = if environment.cloud {
        crate::connect::socket_url(environment).await?
    } else {
        url::Url::parse(&environment.url)?.join("/ws")?
    };
    // A token paired over HTTPS must never travel in clear text.
    anyhow::ensure!(
        url.scheme() == "https",
        "T3 environment URLs must use https"
    );
    url.set_scheme("wss")
        .map_err(|()| anyhow::anyhow!("invalid T3 environment URL"))?;
    url.query_pairs_mut()
        .append_pair("orchestrationProtocol", ORCHESTRATION_PROTOCOL);
    let mut request = url.as_str().into_client_request()?;
    if !environment.cloud {
        request.headers_mut().insert(
            "authorization",
            format!("Bearer {}", environment.token).parse()?,
        );
    }
    let (socket, _) = tokio::time::timeout(CONNECT_TIMEOUT, connect_async(request))
        .await
        .context("timed out connecting to T3")?
        .context("could not connect to T3")?;
    Ok(socket)
}

async fn run(
    environment: Environment,
    mut socket: Socket,
    mut commands: mpsc::UnboundedReceiver<Command>,
) {
    loop {
        if !serve(&mut socket, &mut commands).await {
            return;
        }
        let mut delay = Duration::from_millis(500);
        socket = loop {
            tokio::time::sleep(delay).await;
            if commands.is_closed() {
                return;
            }
            match open(&environment).await {
                Ok(socket) => break socket,
                Err(_) => delay = (delay * 2).min(Duration::from_secs(15)),
            }
        };
    }
}

/// Returns whether to reconnect. Dropping `pending` tells every caller the socket was lost.
async fn serve(socket: &mut Socket, commands: &mut mpsc::UnboundedReceiver<Command>) -> bool {
    let mut pending = Pending::new();
    let mut ping = tokio::time::interval(PING_INTERVAL);
    let mut last_seen = tokio::time::Instant::now();
    loop {
        let outgoing = tokio::select! {
            command = commands.recv() => match command {
                None => return false,
                Some(Command::Request { id, tag, payload, reply }) => {
                    // The caller gave up while the socket was down.
                    if reply.is_closed() {
                        continue;
                    }
                    pending.insert(id, reply);
                    json!({"_tag": "Request", "id": id.to_string(), "tag": tag, "payload": payload, "headers": []})
                }
                Some(Command::Interrupt(id)) => {
                    if pending.remove(&id).is_none() {
                        continue;
                    }
                    json!({"_tag": "Interrupt", "requestId": id.to_string()})
                }
            },
            _ = ping.tick() => {
                if last_seen.elapsed() > SILENCE_LIMIT {
                    return true;
                }
                json!({"_tag": "Ping"})
            }
            frame = socket.next() => {
                last_seen = tokio::time::Instant::now();
                let text = match frame {
                    Some(Ok(Message::Text(text))) => text.to_string(),
                    Some(Ok(Message::Binary(bytes))) => String::from_utf8_lossy(&bytes).into_owned(),
                    Some(Ok(Message::Close(_)) | Err(_)) | None => return true,
                    Some(Ok(_)) => continue,
                };
                let Ok(message) = serde_json::from_str::<Value>(&text) else {
                    continue;
                };
                let messages = match message {
                    Value::Array(messages) => messages,
                    message => vec![message],
                };
                for message in messages {
                    if let Some(ack) = receive(&mut pending, message)
                        && socket.send(Message::text(ack.to_string())).await.is_err()
                    {
                        return true;
                    }
                }
                continue;
            }
        };
        if socket
            .send(Message::text(outgoing.to_string()))
            .await
            .is_err()
        {
            return true;
        }
    }
}

fn receive(pending: &mut Pending, mut message: Value) -> Option<Value> {
    let request_id = match &message["requestId"] {
        Value::String(id) => id.parse().ok(),
        id => id.as_u64(),
    };
    match message["_tag"].as_str()? {
        "Chunk" => {
            if let Some(reply) = pending.get(&request_id?)
                && let Value::Array(values) = message["values"].take()
            {
                let _ = reply.send(Reply::Values(values));
            }
            Some(json!({"_tag": "Ack", "requestId": message["requestId"]}))
        }
        "Exit" => {
            let reply = pending.remove(&request_id?)?;
            let exit = &mut message["exit"];
            let result = if exit["_tag"] == "Success" {
                Ok(exit["value"].take())
            } else {
                Err(failure_text(&exit["cause"]))
            };
            let _ = reply.send(Reply::Done(result));
            None
        }
        "Defect" => {
            let error = failure_text(&message["defect"]);
            for (_, reply) in pending.drain() {
                let _ = reply.send(Reply::Done(Err(error.clone())));
            }
            None
        }
        _ => None,
    }
}

fn failure_text(cause: &Value) -> String {
    fn find(value: &Value) -> Option<String> {
        match value {
            Value::Object(map) => map
                .get("message")
                .and_then(Value::as_str)
                .map(str::to_string)
                .or_else(|| map.values().find_map(find)),
            Value::Array(values) => values.iter().find_map(find),
            _ => None,
        }
    }
    find(cause).unwrap_or_else(|| cause.to_string().chars().take(400).collect())
}
