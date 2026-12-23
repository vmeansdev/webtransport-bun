use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::Arc;

use bytes::BytesMut;
use quinn_proto::{
    ClientConfig, ConnectionHandle, DatagramEvent, Endpoint, EndpointConfig, Event, ServerConfig,
    VarInt,
};
use web_time::Instant;

use super::{InMemoryTicketStore, configure_client_early_data, configure_server_early_data};
use crate::spike::{client_crypto, server_crypto};

const SERVER_ADDR: SocketAddr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 4433));
const CLIENT_ADDR: SocketAddr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 5544));

fn drain_transmits(conn: &mut quinn_proto::Connection, now: Instant, out: &mut Vec<Vec<u8>>) {
    let max = conn.current_mtu() as usize;
    loop {
        let mut buf = Vec::with_capacity(max);
        match conn.poll_transmit(now, 1, &mut buf) {
            Some(_t) => out.push(buf),
            None => break,
        }
    }
}

struct Pair {
    server_ep: Endpoint,
    client_ep: Endpoint,
    server_conns: HashMap<ConnectionHandle, quinn_proto::Connection>,
    client_conns: HashMap<ConnectionHandle, quinn_proto::Connection>,
    to_server: Vec<Vec<u8>>,
    to_client: Vec<Vec<u8>>,
    client_config: ClientConfig,
    now: Instant,
}

impl Pair {
    fn new(
        server_cfg: rustls::ServerConfig,
        client_cfg: rustls::ClientConfig,
    ) -> Result<Self, String> {
        let qcc = quinn_proto::crypto::rustls::QuicClientConfig::try_from(client_cfg)
            .map_err(|e| format!("client quic cfg: {e}"))?;
        Self::new_with_client_config(server_cfg, ClientConfig::new(Arc::new(qcc)))
    }

    fn new_with_client_config(
        server_cfg: rustls::ServerConfig,
        client_config: ClientConfig,
    ) -> Result<Self, String> {
        let qsc = quinn_proto::crypto::rustls::QuicServerConfig::try_from(server_cfg)
            .map_err(|e| format!("server quic cfg: {e}"))?;
        let server_config = ServerConfig::with_crypto(Arc::new(qsc));
        let ep_cfg = Arc::new(EndpointConfig::default());
        Ok(Self {
            server_ep: Endpoint::new(ep_cfg.clone(), Some(Arc::new(server_config)), true, None),
            client_ep: Endpoint::new(ep_cfg, None, true, None),
            server_conns: HashMap::new(),
            client_conns: HashMap::new(),
            to_server: Vec::new(),
            to_client: Vec::new(),
            client_config,
            now: Instant::now(),
        })
    }

    fn begin_connect(&mut self) -> Result<ConnectionHandle, String> {
        let (ch, mut conn) = self
            .client_ep
            .connect(
                self.now,
                self.client_config.clone(),
                SERVER_ADDR,
                "localhost",
            )
            .map_err(|e| format!("connect: {e}"))?;
        drain_transmits(&mut conn, self.now, &mut self.to_server);
        self.client_conns.insert(ch, conn);
        Ok(ch)
    }

    fn drive_once(&mut self) -> Result<(), String> {
        let inbound = std::mem::take(&mut self.to_server);
        for dgram in inbound {
            let mut resp_buf = Vec::new();
            let data = BytesMut::from(&dgram[..]);
            if let Some(ev) =
                self.server_ep
                    .handle(self.now, CLIENT_ADDR, None, None, data, &mut resp_buf)
            {
                match ev {
                    DatagramEvent::NewConnection(incoming) => {
                        let mut accept_buf = Vec::new();
                        match self
                            .server_ep
                            .accept(incoming, self.now, &mut accept_buf, None)
                        {
                            Ok((sch, sconn)) => {
                                self.server_conns.insert(sch, sconn);
                            }
                            Err(e) => return Err(format!("accept: {}", e.cause)),
                        }
                        if !accept_buf.is_empty() {
                            self.to_client.push(accept_buf);
                        }
                    }
                    DatagramEvent::ConnectionEvent(ch, ce) => {
                        if let Some(conn) = self.server_conns.get_mut(&ch) {
                            conn.handle_event(ce);
                        }
                    }
                    DatagramEvent::Response(_t) => {
                        if !resp_buf.is_empty() {
                            self.to_client.push(resp_buf);
                        }
                    }
                }
            }
        }

        let inbound = std::mem::take(&mut self.to_client);
        for dgram in inbound {
            let mut resp_buf = Vec::new();
            let data = BytesMut::from(&dgram[..]);
            if let Some(ev) =
                self.client_ep
                    .handle(self.now, SERVER_ADDR, None, None, data, &mut resp_buf)
            {
                match ev {
                    DatagramEvent::ConnectionEvent(ch, ce) => {
                        if let Some(conn) = self.client_conns.get_mut(&ch) {
                            conn.handle_event(ce);
                        }
                    }
                    DatagramEvent::Response(_t) => {
                        if !resp_buf.is_empty() {
                            self.to_server.push(resp_buf);
                        }
                    }
                    DatagramEvent::NewConnection(_) => {}
                }
            }
        }

        for conn in self.server_conns.values_mut() {
            drain_transmits(conn, self.now, &mut self.to_client);
        }
        for conn in self.client_conns.values_mut() {
            drain_transmits(conn, self.now, &mut self.to_server);
        }

        if self.to_server.is_empty() && self.to_client.is_empty() {
            let mut progressed = false;
            for conn in self.server_conns.values_mut() {
                if conn.poll_timeout().is_some() {
                    conn.handle_timeout(self.now);
                    drain_transmits(conn, self.now, &mut self.to_client);
                    progressed = true;
                }
            }
            for conn in self.client_conns.values_mut() {
                if conn.poll_timeout().is_some() {
                    conn.handle_timeout(self.now);
                    drain_transmits(conn, self.now, &mut self.to_server);
                    progressed = true;
                }
            }
            let _ = progressed;
        }
        Ok(())
    }

    fn drive_until_connected(&mut self, client_ch: ConnectionHandle) -> Result<(), String> {
        let mut client_ok = false;
        let mut server_ok = false;
        for step in 0..400 {
            self.drive_once()?;
            if let Some(conn) = self.client_conns.get_mut(&client_ch) {
                while let Some(ev) = conn.poll() {
                    if matches!(ev, Event::Connected) {
                        client_ok = true;
                    }
                }
                drain_transmits(conn, self.now, &mut self.to_server);
            }
            for conn in self.server_conns.values_mut() {
                while let Some(ev) = conn.poll() {
                    if matches!(ev, Event::Connected) {
                        server_ok = true;
                    }
                }
                drain_transmits(conn, self.now, &mut self.to_client);
            }
            if client_ok && server_ok {
                // Flush NewSessionTicket / tickets into stores.
                for _ in 0..64 {
                    self.drive_once()?;
                    if let Some(conn) = self.client_conns.get_mut(&client_ch) {
                        while conn.poll().is_some() {}
                        drain_transmits(conn, self.now, &mut self.to_server);
                    }
                    for conn in self.server_conns.values_mut() {
                        while conn.poll().is_some() {}
                        drain_transmits(conn, self.now, &mut self.to_client);
                    }
                }
                return Ok(());
            }
            if step == 399 {
                return Err(format!(
                    "did not connect: client={client_ok} server={server_ok}"
                ));
            }
        }
        Ok(())
    }

    fn close_client(&mut self, ch: ConnectionHandle) {
        if let Some(conn) = self.client_conns.get_mut(&ch) {
            conn.close(self.now, VarInt::from_u32(0), bytes::Bytes::new());
        }
        for _ in 0..64 {
            let _ = self.drive_once();
        }
        self.client_conns.clear();
        self.server_conns.clear();
        self.to_server.clear();
        self.to_client.clear();
    }
}

fn configs_with_early_data(
    enable: bool,
    alpn: &[&[u8]],
    client_store: Arc<InMemoryTicketStore>,
    server_store: Arc<InMemoryTicketStore>,
) -> Result<(rustls::ServerConfig, rustls::ClientConfig), String> {
    let (mut server_cfg, _cert) = server_crypto()?;
    server_cfg.alpn_protocols = alpn.iter().map(|p| p.to_vec()).collect();
    configure_server_early_data(&mut server_cfg, enable.then_some(server_store));

    let mut client_cfg = client_crypto()?;
    client_cfg.alpn_protocols = alpn.iter().map(|p| p.to_vec()).collect();
    configure_client_early_data(&mut client_cfg, enable.then_some(client_store));
    Ok((server_cfg, client_cfg))
}

#[test]
fn zero_rtt_resumes_when_tickets_available() {
    let client_store = Arc::new(InMemoryTicketStore::new(64));
    let server_store = Arc::new(InMemoryTicketStore::new(64));
    let (server_cfg, client_cfg) =
        configs_with_early_data(true, &[b"h3"], client_store.clone(), server_store.clone())
            .expect("crypto");
    let mut pair = Pair::new(server_cfg, client_cfg).expect("pair");

    let ch1 = pair.begin_connect().expect("connect1");
    assert!(
        !pair.client_conns[&ch1].has_0rtt(),
        "first connection has no ticket yet"
    );
    pair.drive_until_connected(ch1).expect("handshake1");
    assert!(
        client_store.client_ticket_count("localhost") > 0,
        "server must mint a TLS 1.3 ticket into the client store"
    );
    assert!(
        server_store.server_entry_count() > 0,
        "server stateful session cache must retain resumption state"
    );
    pair.close_client(ch1);

    let ch2 = pair.begin_connect().expect("connect2");
    assert!(
        pair.client_conns[&ch2].has_0rtt(),
        "second connect must offer 0-RTT when tickets exist"
    );
    // Send early application data before the handshake finishes.
    let stream = pair
        .client_conns
        .get_mut(&ch2)
        .unwrap()
        .streams()
        .open(quinn_proto::Dir::Uni)
        .expect("0-rtt open uni");
    let written = pair
        .client_conns
        .get_mut(&ch2)
        .unwrap()
        .send_stream(stream)
        .write(b"early-hello")
        .expect("0-rtt write");
    assert_eq!(written, b"early-hello".len());
    pair.drive_until_connected(ch2).expect("handshake2");
    assert!(
        pair.client_conns[&ch2].accepted_0rtt(),
        "server must accept 0-RTT on matching ALPN / transport params"
    );
}

#[test]
fn zero_rtt_rejected_when_server_disables_early_data() {
    let client_store = Arc::new(InMemoryTicketStore::new(64));
    let server_store = Arc::new(InMemoryTicketStore::new(64));

    // Mint tickets with early data enabled on both sides.
    let (server_cfg, client_cfg) =
        configs_with_early_data(true, &[b"h3"], client_store.clone(), server_store.clone())
            .expect("crypto");
    let mut pair = Pair::new(server_cfg.clone(), client_cfg).expect("pair");
    let ch1 = pair.begin_connect().expect("connect1");
    pair.drive_until_connected(ch1).expect("handshake1");
    assert!(
        client_store.client_ticket_count("localhost") > 0,
        "expected client tickets after first handshake"
    );
    let client_config = pair.client_config.clone();
    pair.close_client(ch1);

    // Keep the original credentials and storage. Change only early data.
    let mut server_cfg2 = server_cfg;
    configure_server_early_data(&mut server_cfg2, None);
    assert_eq!(
        server_cfg2.max_early_data_size, 0,
        "no store must turn early data off"
    );
    let mut pair2 = Pair::new_with_client_config(server_cfg2, client_config).expect("pair2");
    let ch2 = pair2.begin_connect().expect("connect2");
    assert!(
        pair2.client_conns[&ch2].has_0rtt(),
        "client still attempts 0-RTT with cached ticket"
    );
    let stream = pair2
        .client_conns
        .get_mut(&ch2)
        .unwrap()
        .streams()
        .open(quinn_proto::Dir::Uni)
        .expect("open");
    let written = pair2
        .client_conns
        .get_mut(&ch2)
        .unwrap()
        .send_stream(stream)
        .write(b"early-reject-me")
        .expect("write before rejection");
    assert_eq!(written, b"early-reject-me".len());
    pair2.drive_until_connected(ch2).expect("handshake2");
    assert!(
        !pair2.client_conns[&ch2].accepted_0rtt(),
        "server max_early_data_size=0 must reject 0-RTT (fallback to 1-RTT)"
    );
}

#[test]
fn early_data_disabled_skips_0rtt_even_with_shared_store() {
    let store = Arc::new(InMemoryTicketStore::new(16));
    // Establish with early data so tickets exist...
    let (server_on, client_on) =
        configs_with_early_data(true, &[b"h3"], store.clone(), store.clone()).expect("on");
    let mut pair = Pair::new(server_on.clone(), client_on.clone()).expect("pair");
    let ch1 = pair.begin_connect().expect("c1");
    pair.drive_until_connected(ch1).expect("hs1");
    pair.close_client(ch1);
    let available = store.client_ticket_count("localhost");
    assert!(available > 0);
    // Keep verifier identity and the resumption store. A newly built config
    // would silently pass even if the disable switch stopped working.
    let mut client_off = client_on;
    configure_client_early_data(&mut client_off, None);
    assert!(
        !client_off.enable_early_data,
        "no store must stop offering early data"
    );
    let mut pair2 = Pair::new(server_on, client_off).expect("pair2");
    let ch2 = pair2.begin_connect().expect("c2");
    assert_eq!(store.client_ticket_count("localhost"), available - 1);
    assert!(
        !pair2.client_conns[&ch2].has_0rtt(),
        "enable_early_data=false must not offer 0-RTT"
    );
    pair2.drive_until_connected(ch2).expect("hs2");
    assert!(!pair2.client_conns[&ch2].accepted_0rtt());
}

/// The client ticket vault is one per process, and the test harness runs
/// tests in parallel threads. A test that needs its own entry to survive
/// holds this for reading; a test that clears or overfills the vault holds
/// it for writing, so it cannot evict an entry another test is about to
/// import.
pub(crate) static VAULT_TESTS: std::sync::RwLock<()> = std::sync::RwLock::new(());

#[test]
fn export_import_client_tickets_round_trips_across_stores() {
    let _vault = VAULT_TESTS.read().unwrap_or_else(|e| e.into_inner());
    let client_store = Arc::new(InMemoryTicketStore::new(64));
    let server_store = Arc::new(InMemoryTicketStore::new(64));
    let (server_cfg, client_cfg) =
        configs_with_early_data(true, &[b"h3"], client_store.clone(), server_store.clone())
            .expect("crypto");
    let mut pair = Pair::new(server_cfg, client_cfg).expect("pair");
    let ch1 = pair.begin_connect().expect("connect1");
    pair.drive_until_connected(ch1).expect("handshake1");
    let issued = client_store.client_ticket_count("localhost");
    assert!(issued > 0);
    pair.close_client(ch1);

    let blob = client_store
        .export_client_tickets("localhost")
        .expect("export");
    assert_eq!(client_store.client_ticket_count("localhost"), 0);

    // Fresh store + ClientConfig sharing the same crypto base would be
    // required for quinn has_0rtt; here we only assert vault hydrate.
    let hydrated = Arc::new(InMemoryTicketStore::new(64));
    // Looking up the wrong authority must not consume the real ticket.
    assert!(!hydrated.import_client_tickets("other.example", &blob));
    assert_eq!(hydrated.client_ticket_count("other.example"), 0);
    assert!(hydrated.import_client_tickets("localhost", &blob));
    assert_eq!(hydrated.client_ticket_count("localhost"), issued);
    assert!(!hydrated.import_client_tickets("localhost", &blob));
}

#[test]
fn vault_blob_rejects_sequential_u64_forge() {
    let _vault = VAULT_TESTS.read().unwrap_or_else(|e| e.into_inner());
    let client_store = Arc::new(InMemoryTicketStore::new(64));
    let server_store = Arc::new(InMemoryTicketStore::new(64));
    let (server_cfg, client_cfg) =
        configs_with_early_data(true, &[b"h3"], client_store.clone(), server_store)
            .expect("crypto");
    let mut pair = Pair::new(server_cfg, client_cfg).expect("pair");
    let ch1 = pair.begin_connect().expect("connect1");
    pair.drive_until_connected(ch1).expect("handshake1");
    pair.close_client(ch1);

    let blob = client_store
        .export_client_tickets("localhost")
        .expect("export");
    assert_eq!(blob.len(), 4 + 32);
    assert_eq!(&blob[..4], b"WT0T");

    // Legacy sequential forge: WT0T + u64 LE id — wrong length / not in vault.
    let mut forged = Vec::from(*super::CLIENT_TICKET_BLOB_MAGIC);
    forged.extend_from_slice(&1u64.to_le_bytes());
    let hydrated = Arc::new(InMemoryTicketStore::new(64));
    assert!(!hydrated.import_client_tickets("localhost", &forged));

    // Random token of wrong length rejected.
    assert!(!hydrated.import_client_tickets("localhost", &[0u8; 12]));
    // Correct-length garbage token rejected.
    let mut garbage = Vec::from(*super::CLIENT_TICKET_BLOB_MAGIC);
    garbage.extend_from_slice(&[0xAAu8; super::CLIENT_TICKET_TOKEN_LEN]);
    assert!(!hydrated.import_client_tickets("localhost", &garbage));

    // Real blob still works once.
    assert!(hydrated.import_client_tickets("localhost", &blob));
}

#[test]
fn vault_evicts_oldest_when_at_capacity() {
    let _vault = VAULT_TESTS.write().unwrap_or_else(|e| e.into_inner());
    super::client_ticket_vault_clear_for_test();
    let mut blobs = Vec::new();
    const CAP: usize = 64;
    for i in 0..(CAP + 2) {
        let name = format!("host{i}.example");
        let blob = super::client_ticket_vault_put(super::ExportedClientTickets {
            server_name: rustls::pki_types::ServerName::try_from(name).expect("name"),
            kx_hint: None,
            tls13: vec![],
        });
        blobs.push(blob);
    }
    assert_eq!(super::client_ticket_vault_len_for_test(), CAP);
    let probe = Arc::new(InMemoryTicketStore::new(8));
    assert!(
        !probe.import_client_tickets("host0.example", &blobs[0]),
        "oldest vault entry must be gone after overflow"
    );
    assert!(
        !probe.import_client_tickets("host1.example", &blobs[1]),
        "second-oldest must also be gone"
    );
    assert!(probe.import_client_tickets("host2.example", &blobs[2]));
    let newest_name = format!("host{}.example", CAP + 1);
    assert!(probe.import_client_tickets(&newest_name, blobs.last().unwrap()));
}

#[test]
fn real_client_ticket_queue_caps_at_eight_and_drains_exactly_eight() {
    use rustls::client::ClientSessionStore;
    let dest = InMemoryTicketStore::new(64);
    let name = rustls::pki_types::ServerName::try_from("localhost").unwrap();
    let mut issued = 0;
    for _ in 0..9 {
        let source = Arc::new(InMemoryTicketStore::new(64));
        let (server, client) = configs_with_early_data(
            true,
            &[b"h3"],
            source.clone(),
            Arc::new(InMemoryTicketStore::new(64)),
        )
        .unwrap();
        let mut pair = Pair::new(server, client).unwrap();
        let ch = pair.begin_connect().unwrap();
        pair.drive_until_connected(ch).unwrap();
        let count = source.client_ticket_count("localhost");
        assert!(count > 0);
        for _ in 0..count {
            let ticket = source.take_tls13_ticket(&name).unwrap();
            dest.insert_tls13_ticket(name.clone(), ticket);
            issued += 1;
            assert_eq!(dest.client_ticket_count("localhost"), issued.min(8));
        }
        pair.close_client(ch);
        if issued > 8 {
            break;
        }
    }
    assert!(issued > 8);
    for _ in 0..8 {
        assert!(dest.take_tls13_ticket(&name).is_some());
    }
    assert!(dest.take_tls13_ticket(&name).is_none());
}

#[test]
fn vault_restore_requeues_once_and_evicts_the_oldest_when_a_dial_filled_the_gap() {
    let _vault = VAULT_TESTS.write().unwrap_or_else(|e| e.into_inner());
    super::client_ticket_vault_clear_for_test();
    let exported = || super::ExportedClientTickets {
        server_name: rustls::pki_types::ServerName::try_from("restore.example").unwrap(),
        kx_hint: None,
        tls13: vec![],
    };
    let token = [7; super::CLIENT_TICKET_TOKEN_LEN];
    super::client_ticket_vault_restore(token, exported());
    super::client_ticket_vault_restore(token, exported());
    {
        let vault = super::vault::client_ticket_vault()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        assert_eq!(vault.order.iter().copied().collect::<Vec<_>>(), [token]);
    }
    let pending = super::client_ticket_vault_take(&token).unwrap();
    // A concurrent dial can occupy the vacated slot before a mismatched
    // authority returns the ticket. Restoration must still obey the cap.
    for i in 10..74 {
        super::client_ticket_vault_restore([i; super::CLIENT_TICKET_TOKEN_LEN], exported());
    }
    super::client_ticket_vault_restore(token, pending);
    assert_eq!(super::client_ticket_vault_len_for_test(), 64);
    assert!(super::client_ticket_vault_take(&[10; super::CLIENT_TICKET_TOKEN_LEN]).is_none());
    assert!(super::client_ticket_vault_take(&[11; super::CLIENT_TICKET_TOKEN_LEN]).is_some());
    assert!(super::client_ticket_vault_take(&token).is_some());
    super::client_ticket_vault_clear_for_test();
}
