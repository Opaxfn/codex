//! Development entry point: serves one environment on a given socket.

use std::path::PathBuf;

use anyhow::Context;
use codex_t3_backend::Backend;
use codex_t3_backend::Environments;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let mut args = std::env::args_os().skip(1);
    let socket = PathBuf::from(
        args.next()
            .context("usage: codex-t3-backend SOCKET [ENV]")?,
    );
    let name = args.next().and_then(|name| name.into_string().ok());
    let (_, environment) = Environments::load()?.select(name.as_deref())?;
    let directory = socket.parent().context("the socket needs a directory")?;
    codex_uds::prepare_private_socket_directory(directory).await?;
    let backend = Backend::connect(environment).await?;
    for project in backend.projects().await? {
        println!("{}\t{}", project.title, project.root);
    }
    backend.serve(&socket, /*verbose*/ true).await
}
