use super::*;
use std::os::fd::AsRawFd;

/// Room for IP_TOS/IPV6_TCLASS (int), UDP_SEGMENT (u16) and
/// IP_PKTINFO/IPV6_PKTINFO, each CMSG_SPACE-padded; 128 bytes covers all
/// three with margin (quinn-udp sizes its own buffer at 88).
const CTRL_LEN: usize = 128;

#[repr(C, align(8))]
struct Ctrl([u8; CTRL_LEN]);

/// Encode the control messages quinn-udp would encode for `transmit`:
/// ECN as IP_TOS / IPV6_TCLASS and, for a GSO transmit, UDP_SEGMENT.
/// Returns the number of control bytes used. `hdr` keeps a pointer into
/// `ctrl`, so `ctrl` must stay in place until the header has been sent.
fn encode_ctrl(transmit: &Transmit<'_>, ctrl: &mut Ctrl, hdr: &mut libc::msghdr) -> usize {
    hdr.msg_control = ctrl.0.as_mut_ptr() as *mut libc::c_void;
    hdr.msg_controllen = CTRL_LEN as _;
    let mut used = 0usize;
    // SAFETY: `hdr` describes the whole 8-aligned control buffer set above.
    let mut cmsg = unsafe { libc::CMSG_FIRSTHDR(hdr) };
    let ecn = transmit.ecn.map_or(0, |x| x as libc::c_int);
    // ECN is always encoded, as quinn-udp does, so a batched and an
    // unbatched packet carry the same TOS bits.
    // SAFETY: at most three entries are written (int, u16, pktinfo). They take
    // less than `CTRL_LEN` bytes together, so `CMSG_FIRSTHDR` and `CMSG_NXTHDR`
    // return headers inside `ctrl`, which is zeroed and exclusively borrowed.
    unsafe {
        if transmit.destination.is_ipv4() {
            (*cmsg).cmsg_level = libc::IPPROTO_IP;
            (*cmsg).cmsg_type = libc::IP_TOS;
            (*cmsg).cmsg_len = libc::CMSG_LEN(std::mem::size_of::<libc::c_int>() as u32) as _;
            std::ptr::write_unaligned(libc::CMSG_DATA(cmsg) as *mut libc::c_int, ecn);
        } else {
            (*cmsg).cmsg_level = libc::IPPROTO_IPV6;
            (*cmsg).cmsg_type = libc::IPV6_TCLASS;
            (*cmsg).cmsg_len = libc::CMSG_LEN(std::mem::size_of::<libc::c_int>() as u32) as _;
            std::ptr::write_unaligned(libc::CMSG_DATA(cmsg) as *mut libc::c_int, ecn);
        }
        used += libc::CMSG_SPACE(std::mem::size_of::<libc::c_int>() as u32) as usize;
        if let Some(segment) = transmit
            .segment_size
            .filter(|segment| *segment < transmit.contents.len())
        {
            cmsg = libc::CMSG_NXTHDR(hdr, cmsg);
            (*cmsg).cmsg_level = libc::SOL_UDP;
            (*cmsg).cmsg_type = libc::UDP_SEGMENT;
            (*cmsg).cmsg_len = libc::CMSG_LEN(std::mem::size_of::<u16>() as u32) as _;
            std::ptr::write_unaligned(libc::CMSG_DATA(cmsg) as *mut u16, segment as u16);
            used += libc::CMSG_SPACE(std::mem::size_of::<u16>() as u32) as usize;
        }
        // A wildcard-bound endpoint stamps every transmit with the
        // address the peer reached it on; quinn-udp sends that as
        // pktinfo so the reply leaves from the same address.
        match transmit.src_ip {
            Some(IpAddr::V4(v4)) => {
                cmsg = libc::CMSG_NXTHDR(hdr, cmsg);
                (*cmsg).cmsg_level = libc::IPPROTO_IP;
                (*cmsg).cmsg_type = libc::IP_PKTINFO;
                (*cmsg).cmsg_len =
                    libc::CMSG_LEN(std::mem::size_of::<libc::in_pktinfo>() as u32) as _;
                let info = libc::in_pktinfo {
                    ipi_ifindex: 0,
                    ipi_spec_dst: libc::in_addr {
                        s_addr: u32::from_ne_bytes(v4.octets()),
                    },
                    ipi_addr: libc::in_addr { s_addr: 0 },
                };
                std::ptr::write_unaligned(libc::CMSG_DATA(cmsg) as *mut libc::in_pktinfo, info);
                used += libc::CMSG_SPACE(std::mem::size_of::<libc::in_pktinfo>() as u32) as usize;
            }
            Some(IpAddr::V6(v6)) => {
                cmsg = libc::CMSG_NXTHDR(hdr, cmsg);
                (*cmsg).cmsg_level = libc::IPPROTO_IPV6;
                (*cmsg).cmsg_type = libc::IPV6_PKTINFO;
                (*cmsg).cmsg_len =
                    libc::CMSG_LEN(std::mem::size_of::<libc::in6_pktinfo>() as u32) as _;
                let info = libc::in6_pktinfo {
                    ipi6_addr: libc::in6_addr {
                        s6_addr: v6.octets(),
                    },
                    ipi6_ifindex: 0,
                };
                std::ptr::write_unaligned(libc::CMSG_DATA(cmsg) as *mut libc::in6_pktinfo, info);
                used += libc::CMSG_SPACE(std::mem::size_of::<libc::in6_pktinfo>() as u32) as usize;
            }
            None => {}
        }
    }
    hdr.msg_controllen = used as _;
    used
}

pub(super) fn try_send_priority(
    socket: &std::net::UdpSocket,
    transmit: &Transmit<'_>,
) -> PrioritySend {
    let name = socket2::SockAddr::from(transmit.destination);
    let mut iovec = libc::iovec {
        iov_base: transmit.contents.as_ptr() as *mut libc::c_void,
        iov_len: transmit.contents.len(),
    };
    let mut ctrl = Ctrl([0u8; CTRL_LEN]);
    // SAFETY: msghdr is plain C data; null pointers and zero lengths are valid.
    let mut hdr: libc::msghdr = unsafe { std::mem::zeroed() };
    hdr.msg_name = name.as_ptr() as *mut libc::c_void;
    hdr.msg_namelen = name.len();
    hdr.msg_iov = &mut iovec;
    hdr.msg_iovlen = 1;
    encode_ctrl(transmit, &mut ctrl, &mut hdr);
    classify_priority_send(transmit.segment_size, transmit.contents.len(), || {
        // SAFETY: `name`, `iovec` and `ctrl` live on this frame. The iovec
        // points into `transmit.contents`, which the `&Transmit` borrow keeps
        // alive for this whole call, and sendmsg only reads it before it
        // returns. The borrowed socket keeps the fd open.
        let sent = unsafe { libc::sendmsg(socket.as_raw_fd(), &hdr, 0) };
        if sent < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(sent as usize)
        }
    })
}

/// One kernel message per transmit. The headers point into the three slices,
/// each into its own element. Indexing the callers' `Vec`s instead would
/// reborrow every element and invalidate the pointers already stored.
fn build_messages(
    batched: &[&OwnedTransmit],
    names: &[socket2::SockAddr],
    iovecs: &mut [libc::iovec],
    ctrls: &mut [Ctrl],
) -> Vec<libc::mmsghdr> {
    batched
        .iter()
        .zip(names)
        .zip(iovecs.iter_mut().zip(ctrls))
        .map(|((transmit, name), (iovec, ctrl))| {
            // SAFETY: msghdr is plain C data; null pointers and zero lengths are valid.
            let mut hdr: libc::msghdr = unsafe { std::mem::zeroed() };
            hdr.msg_name = name.as_ptr() as *mut libc::c_void;
            hdr.msg_namelen = name.len();
            hdr.msg_iov = iovec;
            hdr.msg_iovlen = 1;
            encode_ctrl(&transmit.as_transmit(), ctrl, &mut hdr);
            libc::mmsghdr {
                msg_hdr: hdr,
                msg_len: 0,
            }
        })
        .collect()
}

pub(super) fn flush(
    socket: &std::net::UdpSocket,
    state: &wtransport::quinn::udp::UdpSocketState,
    pending: &[QueuedTransmit],
    backpressure: &Backpressure,
) -> io::Result<()> {
    let diagnostics = backpressure.diagnostics.as_ref();
    let batched: Vec<&OwnedTransmit> = pending.iter().map(|queued| &queued.transmit).collect();
    if batched.is_empty() {
        return Ok(());
    }
    let names: Vec<socket2::SockAddr> = batched
        .iter()
        .map(|t| socket2::SockAddr::from(t.destination))
        .collect();
    let mut iovecs: Vec<libc::iovec> = batched
        .iter()
        .map(|t| libc::iovec {
            iov_base: t.contents.as_ptr() as *mut libc::c_void,
            iov_len: t.contents.len(),
        })
        .collect();
    let mut ctrls: Vec<Ctrl> = (0..batched.len()).map(|_| Ctrl([0u8; CTRL_LEN])).collect();
    let mut msgs = build_messages(&batched, &names, &mut iovecs, &mut ctrls);
    let fd = socket.as_raw_fd();
    let eagain_interval = std::cell::RefCell::new(None::<Interval>);
    let outcome = drive_send_batch(
        msgs.len(),
        SendEagainMode::Wait,
        |offset, remaining| {
            backpressure.check()?;
            // SAFETY: `drive_send_batch` keeps `offset + remaining` within
            // `msgs`, and everything the headers point to outlives this call.
            let mut send = || unsafe {
                libc::sendmmsg(
                    fd,
                    msgs.as_mut_ptr().add(offset),
                    remaining as libc::c_uint,
                    0,
                )
            };
            #[cfg(test)]
            let mut send = || tests::send_or_block(&mut send);
            let sent = send();
            if sent < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::WouldBlock {
                    let mut interval = eagain_interval.borrow_mut();
                    if interval.is_none() {
                        *interval =
                            diagnostics.and_then(|diag| diag.start(IntervalKind::FlusherEagain));
                    }
                }
                Err(error)
            } else {
                let sent = sent as usize;
                if sent > 0 {
                    if let Some(interval) = eagain_interval.borrow_mut().take() {
                        interval.finish();
                    }
                }
                CALLS.fetch_add(1, Ordering::Relaxed);
                MESSAGES.fetch_add(sent as u64, Ordering::Relaxed);
                Ok(sent)
            }
        },
        || wait_writable(socket, backpressure),
    );
    match outcome {
        SendBatchOutcome::Complete { .. } => {}
        SendBatchOutcome::CongestionDropped { dropped, .. } => {
            CONGESTION_DROPPED.fetch_add(dropped as u64, Ordering::Relaxed);
            return Err(io::ErrorKind::ConnectionAborted.into());
        }
        // EINVAL/EIO on a GSO transmit is how the kernel refuses
        // segmentation; retain the unsent suffix and send its individual
        // segments through quinn-udp's error-preserving primitive.
        SendBatchOutcome::Fallback { offset, .. } => {
            for transmit in &batched[offset..] {
                send_one_fallback(socket, state, transmit, backpressure)?;
            }
            if let Some(interval) = eagain_interval.borrow_mut().take() {
                interval.finish();
            }
        }
        SendBatchOutcome::Error { error, .. } => {
            return Err(error.to_io());
        }
    }
    Ok(())
}

pub(super) fn wait_writable(
    socket: &std::net::UdpSocket,
    backpressure: &Backpressure,
) -> io::Result<()> {
    let started = Instant::now();
    loop {
        backpressure.check()?;
        let mut pfd = libc::pollfd {
            fd: socket.as_raw_fd(),
            events: libc::POLLOUT,
            revents: 0,
        };
        // SAFETY: one live pollfd, and the borrowed socket keeps its fd open.
        let mut poll =
            || unsafe { libc::poll(&mut pfd, 1, CONTROL_POLL.as_millis() as libc::c_int) };
        #[cfg(test)]
        let mut poll = || tests::poll_or_interrupt(&mut poll);
        let result = poll();
        backpressure.check()?;
        if result < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        if pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
            return Err(socket
                .take_error()?
                .unwrap_or_else(|| io::ErrorKind::BrokenPipe.into()));
        }
        if pfd.revents & libc::POLLOUT != 0 {
            // POLLOUT can stay set when a large UDP/GSO write still gets
            // EAGAIN. Bound that retry rate without releasing ring waiters.
            return backpressure
                .wait_control(Duration::from_millis(1).saturating_sub(started.elapsed()));
        }
    }
}

#[cfg(test)]
#[path = "linux_tests.rs"]
mod tests;
