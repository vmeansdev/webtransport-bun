//! `wt_server`.

use crate::config::{ServerSetup, wt_server_config, wt_tls_update};
use crate::engine::{EngineObject, wt_engine};
use crate::fault::{Fault, WT_E_INTERNAL, explained, wt_error};
use crate::handles::{self, Object};
use crate::queue::{Gift, submit, wt_cq, wt_op};
use crate::raw::{Out, export};
use crate::request::RequestObject;
use std::sync::Arc;
use tokio::sync::{Mutex, mpsc};
use webtransport_core::SessionRequest;
use webtransport_core::engine::EngineRef;
use webtransport_core::server::{Server, ServerEvents};

/// A listening server.
pub type wt_server = u64;

/// Requests that wait to be accepted by the application, next to those it
/// holds; more wait in their handshake.
const REQUESTS: usize = 64;

pub(crate) struct ServerObject {
    pub(crate) core: Arc<Server>,
    pub(crate) engine: EngineRef,
    port: u16,
    requests: Arc<Mutex<mpsc::Receiver<SessionRequest>>>,
}

impl Drop for ServerObject {
    fn drop(&mut self) {
        // Begins at the call and goes on without its future.
        drop(self.core.close());
    }
}

pub(crate) fn get(server: wt_server) -> Result<Arc<ServerObject>, Fault> {
    handles::get(server)
}

pub(crate) fn listen(
    engine: wt_engine,
    queue: wt_cq,
    setup: ServerSetup,
    user_data: u64,
    op: Out<'_, wt_op>,
) -> Result<(), Fault> {
    let engine = handles::get::<EngineObject>(engine)?;
    submit(queue, user_data, op, |_| {
        let state = Arc::clone(engine.core.state());
        let (sender, requests) = mpsc::channel(REQUESTS);
        let events = ServerEvents {
            sessions: None,
            requests: Some(sender),
            log: setup.log.then(|| engine.log.sender.clone()),
        };
        // Binding blocks its thread.
        let starting = tokio::task::spawn_blocking(move || {
            let (core, port) = Server::start(&state, setup.config, events)?;
            let server = ServerObject {
                core,
                engine: state,
                port,
                requests: Arc::new(Mutex::new(requests)),
            };
            Ok::<_, Fault>(Gift::Object(Arc::new(server) as Object))
        });
        Ok(async move {
            let lost = |e: tokio::task::JoinError| Fault::new(WT_E_INTERNAL, e.to_string());
            starting
                .await
                .map_err(lost)
                .and_then(|started| started)
                .into()
        })
    })
}

export! {
    /// Binds a socket and starts to listen. It gives a server once the socket
    /// is bound.
    fn wt_server_listen(engine: wt_engine, queue: wt_cq, config: *const wt_server_config, user_data: u64, op: Out<'_, wt_op>, error: Out<'_, wt_error>) {
        explained(error, || {
            // SAFETY: the header's contract for `config`.
            let setup = unsafe { ServerSetup::read(config) }?;
            listen(engine, queue, setup, user_data, op)
        })
    }

    /// The port the server listens on, 0 for an invalid handle.
    fn wt_server_port(server: wt_server) -> u32 {
        get(server).map_or(0, |server| server.port.into())
    }

    /// Waits for a client's request for a session, which passed the rate and
    /// session limits. `WT_RESULT_END` once the server is closed. Requests
    /// nobody takes are refused when their handshake deadline passes.
    fn wt_server_accept(server: wt_server, queue: wt_cq, user_data: u64, op: Out<'_, wt_op>) {
        let server = get(server)?;
        let requests = Arc::clone(&server.requests);
        let engine = Arc::clone(&server.engine);
        submit(queue, user_data, op, |_| Ok(async move {
            let request = requests.lock().await.recv().await;
            let gift = |request| Gift::Object(Arc::new(RequestObject::new(engine, request)) as Object);
            request.map_or(Gift::End, gift).into()
        }))
    }

    /// Changes the server's certificates for the handshakes that follow.
    fn wt_server_update_tls(server: wt_server, update: *const wt_tls_update, error: Out<'_, wt_error>) {
        explained(error, || {
            // SAFETY: the header's contract for `update`.
            let update = unsafe { wt_tls_update::read(update) }?;
            Ok(get(server)?.core.update_tls(update)?)
        })
    }

    /// Stops listening, closes every session with code 3993 and waits for
    /// them. Every call waits for the same close.
    fn wt_server_close(server: wt_server, queue: wt_cq, user_data: u64, op: Out<'_, wt_op>) {
        let server = get(server)?;
        submit(queue, user_data, op, |_| {
            let closing = server.core.close();
            Ok(async move { closing.await.map(|()| Gift::None).into() })
        })
    }

    /// Releases the server, which closes it if it is still open. 0 is fine.
    fn wt_server_release(server: wt_server) {
        handles::release::<ServerObject>(server)
    }
}
