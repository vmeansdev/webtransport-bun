//! Opt-in, bounded Linux receiver-observation channel. No packet-path work.

use std::io;
use std::net::SocketAddr;

const MAX_ENDPOINTS: usize = 128;
#[cfg(any(target_os = "linux", test))]
const MAX_ACK: usize = 16384;
#[cfg(any(target_os = "linux", test))]
const MAX_READY: usize = MAX_ACK - 6;
#[cfg(any(target_os = "linux", test))]
const MAX_FRAMES: usize = 10;
#[cfg(any(target_os = "linux", test))]
const MAX_BYTES: usize = 32768;

fn invalid(message: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("receiver diagnostic: {message}"),
    )
}

fn valid_options(fd: Option<i32>, token: Option<&str>, endpoints: usize) -> io::Result<()> {
    match (fd, token) {
        (None, None) => Ok(()),
        (Some(fd), Some(token))
            if fd >= 3 && valid_token(token) && (1..=MAX_ENDPOINTS).contains(&endpoints) =>
        {
            Ok(())
        }
        _ => Err(invalid(
            "requires paired fd>=3 and 64 lowercase hex token, with 1..=128 endpoints",
        )),
    }
}

fn valid_token(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

// Exception (T1/T2, proposal-p4 4.55): `Config` accumulates flags one at a
// time (`set_fd`, `set_token`), so two `Option`s are its pre-validation shape.
// The pair is checked at parse and again at open, in `Channel::open` and in
// `Protocol::ready` on purpose: they guard a file descriptor handed across a
// process boundary by the supervisor, each layer can be entered on its own,
// and the checks run once per run. Expires if the diagnostic gains a second
// consumer or moves into the shipped addon.
#[derive(Clone, Default)]
pub(crate) struct Config {
    fd: Option<i32>,
    token: Option<String>,
}

impl Config {
    pub(crate) fn set_fd(&mut self, value: Option<String>) -> io::Result<()> {
        if self.fd.is_some() {
            return Err(invalid("duplicate fd option"));
        }
        self.fd = Some(
            value
                .ok_or_else(|| invalid("missing fd"))?
                .parse()
                .map_err(|_| invalid("invalid fd"))?,
        );
        Ok(())
    }

    pub(crate) fn set_token(&mut self, value: Option<String>) -> io::Result<()> {
        if self.token.is_some() {
            return Err(invalid("duplicate token option"));
        }
        self.token = Some(value.ok_or_else(|| invalid("missing token"))?);
        Ok(())
    }

    pub(crate) fn validate(&self, endpoints: usize) -> io::Result<()> {
        valid_options(self.fd, self.token.as_deref(), endpoints)
    }
}

// Framing/state is independent of the socket transport for exact byte tests.
#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum State {
    NotReady,
    /// READY was sent; this many PHASE frames have followed it.
    Phases(usize),
    Ended,
}

#[cfg(any(target_os = "linux", test))]
struct Protocol {
    token: String,
    state: State,
    storm: bool,
    last_ns: u64,
    frames: usize,
    bytes: usize,
}

#[cfg(any(target_os = "linux", test))]
impl Protocol {
    fn new(token: String, storm: bool) -> Self {
        Self {
            token,
            state: State::NotReady,
            storm,
            last_ns: 0,
            frames: 0,
            bytes: 0,
        }
    }

    fn bounded(&mut self, frame: String, cap: usize) -> io::Result<Vec<u8>> {
        if frame.len() > cap
            || self.frames >= MAX_FRAMES
            || frame.len() > MAX_BYTES.saturating_sub(self.bytes)
        {
            return Err(invalid("outbound frame/byte cap"));
        }
        self.frames += 1;
        self.bytes += frame.len();
        Ok(frame.into_bytes())
    }

    fn ready(&mut self, addresses: &[SocketAddr], pid: u32, ns: u64) -> io::Result<Vec<u8>> {
        if self.state != State::NotReady
            || !valid_token(&self.token)
            || pid == 0
            || ns == 0
            || !(1..=MAX_ENDPOINTS).contains(&addresses.len())
        {
            return Err(invalid("invalid READY state/map"));
        }
        let mut unique = std::collections::HashSet::new();
        let mut frame = format!(
            "G6RD1\tREADY\t{}\t{pid}\t{ns}\t{}\n",
            self.token,
            addresses.len()
        );
        for (index, address) in addresses.iter().enumerate() {
            if address.port() == 0 || !unique.insert(*address) {
                return Err(invalid("duplicate or unbound endpoint"));
            }
            frame.push_str(&format!("{index}\t{address}\n"));
        }
        let result = self.bounded(frame, MAX_READY)?;
        self.state = State::Phases(0);
        self.last_ns = ns;
        Ok(result)
    }

    fn phases(&self) -> &'static [&'static str] {
        if self.storm {
            &[
                "connect",
                "steady",
                "drain",
                "storm",
                "post-storm",
                "idle",
                "stop",
            ]
        } else {
            &["connect", "steady", "drain", "idle", "stop"]
        }
    }

    fn phase(&mut self, name: &str, before: u64, after: u64) -> io::Result<Vec<u8>> {
        let State::Phases(sent) = self.state else {
            return Err(invalid("phase order/clock regression"));
        };
        if self.phases().get(sent) != Some(&name)
            || before == 0
            || before < self.last_ns
            || after < before
        {
            return Err(invalid("phase order/clock regression"));
        }
        let result = self.bounded(
            format!(
                "G6RD1\tPHASE\t{}\t{}\t{name}\t{before}\t{after}\n",
                self.token,
                sent + 1
            ),
            512,
        )?;
        self.state = State::Phases(sent + 1);
        self.last_ns = after;
        Ok(result)
    }

    fn end(&mut self, ns: u64) -> io::Result<Vec<u8>> {
        if self.state != State::Phases(self.phases().len()) || ns == 0 || ns < self.last_ns {
            return Err(invalid("premature/duplicate END or clock regression"));
        }
        let result = self.bounded(
            format!(
                "G6RD1\tEND\t{}\t{}\t{ns}\n",
                self.token,
                self.phases().len() + 1
            ),
            512,
        )?;
        self.state = State::Ended;
        Ok(result)
    }
}

/// Own the inherited FD before endpoint construction/runtime startup can reuse
/// a mistakenly closed descriptor. Disabled mode does no diagnostic I/O or clock work.
pub(crate) struct Diagnostic {
    #[cfg(target_os = "linux")]
    channel: Option<linux::Channel>,
}

impl Diagnostic {
    pub(crate) fn open(config: &Config, storm: bool) -> io::Result<Self> {
        #[cfg(target_os = "linux")]
        {
            let channel = match (config.fd, config.token.as_deref()) {
                (None, None) => None,
                (Some(fd), Some(token)) => {
                    Some(linux::Channel::open(fd, token.to_string(), storm)?)
                }
                _ => return Err(invalid("unpaired options")),
            };
            Ok(Self { channel })
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = storm;
            if config.fd.is_some() || config.token.is_some() {
                return Err(invalid("enabled mode requires Linux"));
            }
            Ok(Self {})
        }
    }

    #[cfg_attr(
        not(target_os = "linux"),
        expect(
            clippy::unused_async,
            reason = "one signature for both platforms; only the Linux channel awaits its ACK"
        )
    )]
    pub(crate) async fn start(&mut self, addresses: &[SocketAddr]) -> io::Result<()> {
        #[cfg(target_os = "linux")]
        if let Some(channel) = self.channel.as_mut() {
            return channel.start(addresses).await;
        }
        let _ = addresses;
        Ok(())
    }

    pub(crate) fn boundary<T>(&mut self, name: &str, change: impl FnOnce() -> T) -> io::Result<T> {
        #[cfg(target_os = "linux")]
        if let Some(channel) = self.channel.as_mut() {
            return channel.boundary(name, change);
        }
        let _ = name;
        Ok(change())
    }

    pub(crate) fn end(&mut self) -> io::Result<()> {
        #[cfg(target_os = "linux")]
        if let Some(channel) = self.channel.as_mut() {
            return channel.end();
        }
        Ok(())
    }
}

#[cfg(target_os = "linux")]
mod linux;

#[cfg(test)]
#[path = "receiver_diagnostic_tests.rs"]
mod tests;
