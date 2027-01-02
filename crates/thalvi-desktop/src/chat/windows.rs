//! Starts the local chat runtime without a console window on Windows.

use super::Line;
use crate::host::loopback_server;
use crate::models::{Asset, ModelKind};
use crate::secondary::client::HelperClient;
use http::Extensions;
use hyper_util::client::legacy::connect::{Connection, HttpInfo};
use std::future::Future;
use std::io;
use std::os::windows::io::{AsHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::pin::Pin;
use std::process::{Child, Command};
use std::sync::Arc;
use std::task::{Context, Poll};
use tower::{BoxError, Layer, Service};

pub(super) fn no_window(command: &mut Command) {
    command.creation_flags(0x0800_0000);
}

/// A port that was free a moment ago. Another program can take or share it, which [`client`] notices.
#[expect(
    clippy::disallowed_methods,
    reason = "platform: llama-server takes a port number and no open socket"
)]
pub(super) fn line() -> io::Result<Line> {
    Ok(Line::at_port(
        std::net::TcpListener::bind(("127.0.0.1", 0))?
            .local_addr()?
            .port(),
    ))
}

/// Sends nothing over a connection that another process than `server` answers.
pub(super) fn client(line: &Line, server: &Child) -> io::Result<HelperClient> {
    let server = Arc::new(Server {
        pid: server.id(),
        _process: server.as_handle().try_clone_to_owned()?,
    });
    HelperClient::new(line.origin.clone(), |client| {
        client.connector_layer(OnlyTo(server))
    })
}

struct Server {
    pid: u32,
    /// Keeps Windows from giving `pid` to another process.
    _process: OwnedHandle,
}

impl Server {
    fn answers(&self, connection: &impl Connection) -> io::Result<()> {
        let mut extras = Extensions::new();
        connection.connected().get_extras(&mut extras);
        let owner = match extras.get::<HttpInfo>() {
            Some(ends) => loopback_server(ends.remote_addr(), ends.local_addr())?,
            None => None,
        };
        if owner == Some(self.pid) {
            Ok(())
        } else {
            Err(io::Error::other(
                "another program answers on the writing server's port",
            ))
        }
    }
}

#[derive(Clone)]
struct OnlyTo(Arc<Server>);

impl<S> Layer<S> for OnlyTo {
    type Service = Checked<S>;

    fn layer(&self, connect: S) -> Checked<S> {
        Checked {
            connect,
            server: Arc::clone(&self.0),
        }
    }
}

/// Connects with `connect`, then hands the connection over only when `server` answers it.
#[derive(Clone)]
struct Checked<S> {
    connect: S,
    server: Arc<Server>,
}

impl<S, T> Service<T> for Checked<S>
where
    S: Service<T, Error = BoxError>,
    S::Response: Connection,
    S::Future: Send + 'static,
{
    type Response = S::Response;
    type Error = BoxError;
    type Future = Pin<Box<dyn Future<Output = Result<S::Response, BoxError>> + Send>>;

    fn poll_ready(&mut self, context: &mut Context<'_>) -> Poll<Result<(), BoxError>> {
        self.connect.poll_ready(context)
    }

    fn call(&mut self, target: T) -> Self::Future {
        let connecting = self.connect.call(target);
        let server = Arc::clone(&self.server);
        Box::pin(async move {
            let connection = connecting.await?;
            server.answers(&connection)?;
            Ok(connection)
        })
    }
}

pub(super) const CPU_ARCHIVE: Asset<'static> = archive!(
    "llama-b12255-bin-win-cpu-x64.zip",
    24_931_718,
    "ec06d7b2f3fc4f7cff3e395e3e85c0de5f928b6a62a8647bbf85776351385597"
);
pub(super) const VULKAN_ARCHIVE: Asset<'static> = archive!(
    "llama-b12255-bin-win-vulkan-x64.zip",
    37_897_090,
    "12460d097486a06eb1c3b745194eb1436d315bcc23003a74a40a11e2721167c8"
);
