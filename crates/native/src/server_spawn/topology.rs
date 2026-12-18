//! Bind-time port sharing and early-data modes for one server instance.

use crate::reuseport_steering::ReusePortSteering;

/// How one bind socket is shared with sibling sockets on the same port.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SocketSharing {
    Exclusive,
    /// `SO_REUSEPORT`. Unix only; elsewhere the bind is refused.
    ReusePort,
}

/// Port sharing for one server instance. Steering exists only inside a
/// reuse-port group, so no value can carry a steering the bind ignores.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum PortSharing {
    #[default]
    Exclusive,
    /// `SO_REUSEPORT` so sibling processes can share the port.
    ReusePort {
        /// Wire the bound socket into a pinned BPF reuseport sockarray (and
        /// optionally attach the pinned steering program) so the kernel routes
        /// by QUIC-LB CID instead of 4-tuple hash. Parsing refuses it without
        /// `quic_lb`; Linux only. Fail-closed at bind.
        steering: Option<ReusePortSteering>,
    },
}

/// What a server does with 0-RTT early data.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum EarlyData {
    #[default]
    Off,
    /// Accept 0-RTT; surface the session once the handshake confirms.
    ZeroRtt,
    /// Accept 0-RTT and surface the session before the handshake confirms
    /// (`allowEarlySession`, the replay-safety opt-out).
    ZeroRttEarlySession,
}

impl EarlyData {
    /// Maps the two JavaScript options. `allowEarlySession` without
    /// `enable0Rtt` has no 0-RTT session to surface early, so it is `Off`.
    pub(crate) const fn from_options(enable_0rtt: bool, allow_early_session: bool) -> Self {
        match (enable_0rtt, allow_early_session) {
            (false, _) => Self::Off,
            (true, false) => Self::ZeroRtt,
            (true, true) => Self::ZeroRttEarlySession,
        }
    }

    pub(crate) const fn accepts_0rtt(self) -> bool {
        !matches!(self, Self::Off)
    }

    pub(crate) const fn surfaces_early_session(self) -> bool {
        matches!(self, Self::ZeroRttEarlySession)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn early_data_maps_both_options_to_one_mode() {
        let cases = [
            ((false, false), EarlyData::Off, false, false),
            ((false, true), EarlyData::Off, false, false),
            ((true, false), EarlyData::ZeroRtt, true, false),
            ((true, true), EarlyData::ZeroRttEarlySession, true, true),
        ];
        for ((enable, allow), mode, accepts, early) in cases {
            let got = EarlyData::from_options(enable, allow);
            assert_eq!(got, mode, "enable0Rtt={enable} allowEarlySession={allow}");
            assert_eq!(got.accepts_0rtt(), accepts, "{mode:?} accepts 0-RTT");
            assert_eq!(
                got.surfaces_early_session(),
                early,
                "{mode:?} early session"
            );
        }
    }
}
