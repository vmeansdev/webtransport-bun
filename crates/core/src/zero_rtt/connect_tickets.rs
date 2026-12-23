//! One connect's view of its identity's shared ticket store.

use super::*;

/// Passes everything through to the shared store and remembers whether this
/// connect was the one to take a ticket that allows early data.
#[derive(Debug)]
pub struct ConnectTickets {
    store: Arc<ZeroRttTicketStore>,
    took_early_data: AtomicBool,
}

impl ConnectTickets {
    /// Puts `config`, one connect's clone of the shared configuration, on its
    /// own view of `store`. The clone keeps the shared verifier and client
    /// authentication, which is what rustls compares before it resumes.
    pub fn attach(config: &mut rustls::ClientConfig, store: Arc<ZeroRttTicketStore>) -> Arc<Self> {
        let tickets = Arc::new(Self {
            store,
            took_early_data: AtomicBool::new(false),
        });
        config.resumption =
            rustls::client::Resumption::store(Arc::clone(&tickets) as Arc<dyn ClientSessionStore>);
        tickets
    }

    pub fn offered_early_data(&self) -> bool {
        self.took_early_data.load(Ordering::Relaxed)
    }
}

impl ClientSessionStore for ConnectTickets {
    fn set_kx_hint(&self, server_name: ServerName<'static>, group: rustls::NamedGroup) {
        self.store.set_kx_hint(server_name, group);
    }

    fn kx_hint(&self, server_name: &ServerName<'_>) -> Option<rustls::NamedGroup> {
        self.store.kx_hint(server_name)
    }

    fn set_tls12_session(
        &self,
        server_name: ServerName<'static>,
        value: rustls::client::Tls12ClientSessionValue,
    ) {
        self.store.set_tls12_session(server_name, value);
    }

    fn tls12_session(
        &self,
        server_name: &ServerName<'_>,
    ) -> Option<rustls::client::Tls12ClientSessionValue> {
        self.store.tls12_session(server_name)
    }

    fn remove_tls12_session(&self, server_name: &ServerName<'static>) {
        self.store.remove_tls12_session(server_name);
    }

    fn insert_tls13_ticket(
        &self,
        server_name: ServerName<'static>,
        value: rustls::client::Tls13ClientSessionValue,
    ) {
        self.store.insert_tls13_ticket(server_name, value);
    }

    fn take_tls13_ticket(
        &self,
        server_name: &ServerName<'static>,
    ) -> Option<rustls::client::Tls13ClientSessionValue> {
        let ticket = self.store.take_tls13_ticket(server_name)?;
        if ticket.max_early_data_size() > 0 {
            self.took_early_data.store(true, Ordering::Relaxed);
        }
        Some(ticket)
    }
}
