#![forbid(unsafe_code)]

use std::{env, error::Error, io};

use openmix_call_server::{Config, serve};
use tokio::net::TcpListener;

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let mut dev = false;
    for argument in env::args_os().skip(1) {
        match argument.to_str() {
            Some("--dev-insecure-ephemeral-key") => dev = true,
            Some("--help" | "-h") => {
                println!("Usage: openmix-call-server [--dev-insecure-ephemeral-key]");
                return Ok(());
            }
            _ => {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "unknown argument").into());
            }
        }
    }
    let config = Config::from_env(dev)?;
    let listener = TcpListener::bind(config.bind_addr()).await?;
    eprintln!(
        "openmix-call-server listening on {}",
        listener.local_addr()?
    );
    serve(listener, config).await?;
    Ok(())
}
