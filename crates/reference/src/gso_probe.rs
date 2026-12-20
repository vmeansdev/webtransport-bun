//! Reports what quinn-udp actually negotiated on this host: whether the
//! UDP_SEGMENT (GSO) probe succeeded and what receive batching (GRO) is
//! available. quinn silently falls back to one-packet-per-sendmsg when the
//! probe fails, so this is the only direct way to see which world the bench
//! runner is in.

#![expect(
    clippy::print_stdout,
    reason = "CLI output is the tool's interface; tests/stdout_contract.rs pins which stream each line uses"
)]

use std::net::UdpSocket;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let socket = UdpSocket::bind("0.0.0.0:0").map_err(|e| format!("bind probe socket: {e}"))?;
    let state = quinn_udp::UdpSocketState::new((&socket).into())
        .map_err(|e| format!("init quinn-udp state: {e}"))?;

    let gso = state.max_gso_segments();
    let gro = state.gro_segments();

    println!("quinn-udp max_gso_segments = {gso}");
    println!("quinn-udp gro_segments     = {gro}");
    println!(
        "verdict: GSO {}, GRO {}",
        if gso > 1 {
            "ACTIVE"
        } else {
            "INACTIVE (1 packet per sendmsg)"
        },
        if gro > 1 { "ACTIVE" } else { "INACTIVE" },
    );
    Ok(())
}
