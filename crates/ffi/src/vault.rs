//! Moving the tickets that 0-RTT connects need.

use crate::buffer::{Held, wt_buf};
use crate::config::wt_client_trust;
use crate::engine::{EngineObject, wt_engine};
use crate::fault::{Fault, explained, wt_error};
use crate::handles;
use crate::raw::{self, Out, export, required};
use webtransport_core::error::WtError;
use webtransport_core::zero_rtt;

fn refused(text: String) -> Fault {
    WtError::from_wire(text).into()
}

export! {
    /// Takes the session tickets that connects with this `trust` collected, for
    /// `server_name` or, if that is empty, for every server. It gives a buffer
    /// with a token for `wt_engine_import_tickets`, or null if there are none.
    /// The tickets stay in this process, in memory: a token means nothing to
    /// another engine or after a restart.
    fn wt_engine_export_tickets(engine: wt_engine, trust: *const wt_client_trust, server_name: *const u8, server_name_len: usize, out: Out<'_, Option<Box<wt_buf>>>, error: Out<'_, wt_error>) {
        explained(error, || {
            let out = required(out)?;
            out.write(None);
            let engine = handles::get::<EngineObject>(engine)?;
            // SAFETY: the header's contract for `trust`.
            let trust = unsafe { wt_client_trust::read(trust) }?;
            // SAFETY: the header's contract for `server_name`.
            let name = unsafe { raw::text(server_name, server_name_len) }?.to_owned();
            let state = &engine.core.state().zero_rtt;
            let token = zero_rtt::export_vault(state, &trust, Some(name)).map_err(refused)?;
            out.write(token.map(|token| Box::new(wt_buf::new(Held::Texts(vec![token])))));
            Ok(())
        })
    }

    /// Gives tickets back for connects with this `trust` to use. `imported` is
    /// 0 if the token was used before or is unknown.
    fn wt_engine_import_tickets(engine: wt_engine, trust: *const wt_client_trust, token: *const u8, token_len: usize, imported: Out<'_, u8>, error: Out<'_, wt_error>) {
        explained(error, || {
            let imported = required(imported)?;
            imported.write(0);
            let engine = handles::get::<EngineObject>(engine)?;
            // SAFETY: the header's contract for `trust`.
            let trust = unsafe { wt_client_trust::read(trust) }?;
            // SAFETY: the header's contract for `token`.
            let token = unsafe { raw::text(token, token_len) }?;
            let state = &engine.core.state().zero_rtt;
            let found = zero_rtt::import_vault(state, &trust, token).map_err(refused)?;
            imported.write(found.into());
            Ok(())
        })
    }
}
