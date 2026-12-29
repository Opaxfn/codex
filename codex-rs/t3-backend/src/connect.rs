//! T3 Connect device authorization and proof-bound WebSocket tickets.
use crate::{Environment, Environments};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use ring::{
    digest,
    rand::SystemRandom,
    signature::{self, KeyPair},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs,
    path::PathBuf,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use url::Url;

const RELAY: &str = "https://relay.t3.codes";
const CLIENT: &str = "hzxSgY2cH10sDU2r";
const TOKEN: &str = "https://clerk.t3.codes/oauth/token";
const EXCHANGE: &str = "urn:ietf:params:oauth:grant-type:token-exchange";
const ACCESS: &str = "urn:ietf:params:oauth:token-type:access_token";

fn http() -> Result<reqwest::Client> {
    codex_utils_rustls_provider::ensure_rustls_crypto_provider();
    Ok(reqwest::Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(20))
        .build()?)
}

fn path() -> Result<PathBuf> {
    Ok(Environments::path()?.with_file_name("connect.json"))
}

fn now() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}

#[derive(Serialize, Deserialize)]
struct Session {
    access: String,
    refresh: String,
    expires: u64,
    key: String,
}

fn field<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .with_context(|| format!("Missing {key} in T3 response"))
}

async fn login(client: &reqwest::Client) -> Result<Value> {
    let device: Value = client
        .post("https://clerk.t3.codes/oauth/device_authorization")
        .form(&[
            ("client_id", CLIENT),
            ("scope", "openid profile email offline_access"),
        ])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let uri = field(&device, "verification_uri")?;
    let link = device["verification_uri_complete"].as_str().unwrap_or(uri);
    ensure!(
        Url::parse(link)?.scheme() == "https",
        "Invalid verification URL"
    );
    eprintln!(
        "Sign in to T3 Connect at {uri} with code {}",
        field(&device, "user_code")?
    );
    let _ = webbrowser::open(link);
    let mut interval = device["interval"].as_u64().unwrap_or(5).max(1);
    let deadline = now()? + device["expires_in"].as_u64().unwrap_or(600);
    while now()? < deadline {
        tokio::time::sleep(Duration::from_secs(interval)).await;
        let response = client
            .post(TOKEN)
            .form(&[
                ("client_id", CLIENT),
                ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                ("device_code", field(&device, "device_code")?),
            ])
            .send()
            .await;
        let Ok(response) = response else {
            interval = (interval * 2).min(60);
            continue;
        };
        if response.status().is_server_error() {
            continue;
        }
        let data: Value = response.json().await?;
        match data["error"].as_str() {
            Some("authorization_pending") => continue,
            Some("slow_down") => interval += 5,
            Some(error) => bail!("T3 sign-in failed ({error})"),
            None => return Ok(data),
        }
    }
    bail!("T3 sign-in expired. Run t3cli login again.")
}

async fn session(client: &reqwest::Client, force: bool) -> Result<Session> {
    let file = path()?;
    let dir = file.parent().context("Missing config directory")?;
    fs::create_dir_all(dir)?;
    let lock = fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(file.with_extension("lock"))?;
    while let Err(error) = lock.try_lock() {
        if !matches!(error, std::fs::TryLockError::WouldBlock) {
            return Err(error.into());
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let mut saved: Session = if file.try_exists()? && !force {
        serde_json::from_slice(&fs::read(&file)?)?
    } else {
        let key = signature::EcdsaKeyPair::generate_pkcs8(
            &signature::ECDSA_P256_SHA256_FIXED_SIGNING,
            &SystemRandom::new(),
        )
        .map_err(|_| anyhow::anyhow!("Could not create device key"))?;
        Session {
            access: String::new(),
            refresh: String::new(),
            expires: 0,
            key: B64.encode(key.as_ref()),
        }
    };
    if saved.expires > now()? + 60 {
        return Ok(saved);
    }
    let data = if saved.refresh.is_empty() {
        login(client).await?
    } else {
        client
            .post(TOKEN)
            .form(&[
                ("grant_type", "refresh_token"),
                ("client_id", CLIENT),
                ("refresh_token", &saved.refresh),
            ])
            .send()
            .await?
            .error_for_status()
            .context("T3 session refresh failed. Run t3cli login to sign in again.")?
            .json()
            .await?
    };
    saved.access = field(&data, "access_token")?.into();
    saved.expires = now()? + data["expires_in"].as_u64().unwrap_or(300);
    if let Some(token) = data["refresh_token"].as_str() {
        saved.refresh = token.into()
    }
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(&mut tmp, &saved)?;
    tmp.as_file().sync_all()?;
    tmp.persist(file)?;
    Ok(saved)
}

impl Environments {
    pub async fn discover(force: bool) -> Result<Self> {
        if !force && !path()?.try_exists()? && Self::path()?.try_exists()? {
            let local = Self::load()?;
            if !local.environments.is_empty() {
                return Ok(local);
            }
        }
        let client = http()?;
        let account = session(&client, force).await?;
        let list: Value = client
            .get(format!("{RELAY}/v1/environments"))
            .bearer_auth(account.access)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let mut environments = std::collections::BTreeMap::new();
        for host in list["environments"]
            .as_array()
            .context("Invalid T3 environment list")?
        {
            let id = field(host, "environmentId")?;
            let label = field(host, "label")?.replace(char::is_control, "");
            let name = if environments.contains_key(&label) {
                format!("{label}-{id}")
            } else {
                label
            };
            environments.insert(
                name,
                Environment {
                    environment_id: id.into(),
                    url: origin(&host["endpoint"])?,
                    token: String::new(),
                    cloud: true,
                },
            );
        }
        ensure!(
            !environments.is_empty(),
            "No linked machines. Enable T3 Connect on your host."
        );
        Ok(Self {
            default: None,
            environments,
        })
    }
}

fn origin(endpoint: &Value) -> Result<String> {
    let url = Url::parse(field(endpoint, "httpBaseUrl")?)?;
    ensure!(
        url.scheme() == "https"
            && url
                .host_str()
                .is_some_and(|host| host.ends_with(".t3coderelay.com")),
        "Unexpected T3 tunnel origin"
    );
    Ok(url.origin().ascii_serialization())
}

fn hash(data: &str) -> String {
    B64.encode(digest::digest(&digest::SHA256, data.as_bytes()))
}

struct Device {
    key: signature::EcdsaKeyPair,
    jwk: Value,
}
impl Device {
    fn load(encoded: &str) -> Result<Self> {
        let key = signature::EcdsaKeyPair::from_pkcs8(
            &signature::ECDSA_P256_SHA256_FIXED_SIGNING,
            &B64.decode(encoded)?,
            &SystemRandom::new(),
        )
        .map_err(|_| anyhow::anyhow!("Invalid T3 device key"))?;
        let point = key.public_key().as_ref();
        let jwk = json!({"crv":"P-256","kty":"EC","x":B64.encode(&point[1..33]),"y":B64.encode(&point[33..])});
        Ok(Self { key, jwk })
    }
    fn proof(&self, method: &str, url: &str, token: Option<&str>) -> Result<String> {
        let header = json!({"typ":"dpop+jwt","alg":"ES256","jwk":self.jwk});
        let mut body = json!({"htm":method,"htu":url,"iat":now()?,"jti":uuid::Uuid::new_v4()});
        if let Some(token) = token {
            body["ath"] = json!(hash(token))
        }
        let input = format!(
            "{}.{}",
            B64.encode(header.to_string()),
            B64.encode(body.to_string())
        );
        let sig = self
            .key
            .sign(&SystemRandom::new(), input.as_bytes())
            .map_err(|_| anyhow::anyhow!("Device signing failed"))?;
        Ok(format!("{input}.{}", B64.encode(sig)))
    }
}

pub async fn socket_url(env: &Environment) -> Result<Url> {
    let client = http()?;
    let account = session(&client, false).await?;
    let device = Device::load(&account.key)?;
    let exchange = format!("{RELAY}/v1/client/dpop-token");
    let response = client
        .post(&exchange)
        .header("DPoP", device.proof("POST", &exchange, None)?)
        .form(&[
            ("grant_type", EXCHANGE),
            ("subject_token", account.access.as_str()),
            ("subject_token_type", ACCESS),
            ("requested_token_type", ACCESS),
            ("resource", RELAY),
            ("scope", "environment:connect"),
            ("client_id", "t3-cli"),
        ])
        .send()
        .await?
        .error_for_status()
        .context("T3 relay rejected the CLI token exchange")?;
    let relay: Value = response.json().await?;
    let token = field(&relay, "access_token")?;
    let mut connect = Url::parse(RELAY)?;
    connect
        .path_segments_mut()
        .map_err(|_| anyhow::anyhow!("Invalid relay"))?
        .extend(["v1", "environments", &env.environment_id, "connect"]);
    let host: Value = client
        .post(connect.clone())
        .header("DPoP", device.proof("POST", connect.as_str(), Some(token))?)
        .header("Authorization", format!("DPoP {token}"))
        .json(&json!({"clientKeyThumbprint":hash(&device.jwk.to_string())}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    ensure!(
        field(&host, "environmentId")? == env.environment_id,
        "T3 environment mismatch"
    );
    let base = origin(&host["endpoint"])?;
    let url = format!("{base}/oauth/token");
    let access: Value = client
        .post(&url)
        .header("DPoP", device.proof("POST", &url, None)?)
        .form(&[
            ("grant_type", EXCHANGE),
            ("subject_token", field(&host, "credential")?),
            (
                "subject_token_type",
                "urn:t3:params:oauth:token-type:environment-bootstrap",
            ),
            ("requested_token_type", ACCESS),
            ("client_label", "t3cli"),
        ])
        .send()
        .await?
        .error_for_status()
        .context("Host refused sign-in. Check pending device approvals in T3 Code.")?
        .json()
        .await?;
    let token = field(&access, "access_token")?;
    let url = format!("{base}/api/auth/websocket-ticket/rpc");
    let result: Value = client
        .post(&url)
        .header("Authorization", format!("DPoP {token}"))
        .header("DPoP", device.proof("POST", &url, Some(token))?)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let ticket = field(&result, "ticket")?;
    let mut ws = Url::parse(&format!("{base}/ws"))?;
    let proof = device.proof("GET", ws.as_str(), Some(ticket))?;
    ws.query_pairs_mut()
        .append_pair("wsTicket", ticket)
        .append_pair("dpop", &proof)
        .append_pair("connectionMethod", "relay");
    Ok(ws)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_untrusted_tunnels() {
        for url in [
            "http://host.t3coderelay.com",
            "https://host.t3coderelay.com.example.org",
        ] {
            assert!(origin(&json!({"httpBaseUrl":url})).is_err());
        }
    }

    #[test]
    fn websocket_proof_binds_ticket_and_url() -> Result<()> {
        let key = signature::EcdsaKeyPair::generate_pkcs8(
            &signature::ECDSA_P256_SHA256_FIXED_SIGNING,
            &SystemRandom::new(),
        )
        .map_err(|_| anyhow::anyhow!("key generation failed"))?;
        let device = Device::load(&B64.encode(key.as_ref()))?;
        let url = "https://test.t3coderelay.com/ws";
        let proof = device.proof("GET", url, Some("ticket"))?;
        let (input, sig) = proof.rsplit_once('.').context("missing signature")?;
        signature::UnparsedPublicKey::new(
            &signature::ECDSA_P256_SHA256_FIXED,
            device.key.public_key().as_ref(),
        )
        .verify(input.as_bytes(), &B64.decode(sig)?)
        .map_err(|_| anyhow::anyhow!("bad proof"))?;
        let body: Value =
            serde_json::from_slice(&B64.decode(input.split_once('.').context("missing body")?.1)?)?;
        assert_eq!(body["ath"], hash("ticket"));
        assert_eq!(body["htu"], url);
        Ok(())
    }
}
