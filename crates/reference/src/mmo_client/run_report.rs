use super::*;
use std::sync::atomic::Ordering;

pub(super) struct ReportInputs<'a> {
    pub(super) options: &'a Options,
    pub(super) setup: &'a RunSetup,
    pub(super) started_at_iso: &'a str,
    pub(super) pre_registration_sha256: &'a String,
    pub(super) connect: &'a ConnectPhase,
    pub(super) steady: &'a SteadyReadings,
    pub(super) idle: &'a IdleReadings,
    pub(super) anchored: &'a AnchoredStorm,
    pub(super) storm_ran: bool,
}

struct Collected {
    accepts: Vec<u64>,
    reconnects: Vec<u64>,
    recorded_errors: Vec<String>,
    connect_start_proof: ConnectStartProof,
    endpoint_source_addresses: String,
    reconnect_total_ms: u64,
    reconnect_mean_ms: Option<f64>,
}

impl ReportInputs<'_> {
    pub(super) fn to_json(&self) -> String {
        let collected = self.collect();
        // Sampled before the session counters and window stats that the
        // sections below read, as the original single format! did.
        let host_udp_field = self.host_udp_field();
        let head = self.head_json(&collected);
        let mid = self.mid_json(&collected);
        let tail = self.tail_json(&collected, host_udp_field);
        format!("{head}{mid}{tail}")
    }

    fn collect(&self) -> Collected {
        let shared = &self.setup.shared;
        let source_addresses = &self.setup.source_addresses;
        let handles = &self.connect.handles;
        let mut accepts = shared
            .latencies
            .lock()
            .map(|l| l.clone())
            .unwrap_or_default();
        accepts.sort_unstable();
        let mut reconnects = shared
            .reconnect_latencies
            .lock()
            .map(|l| l.clone())
            .unwrap_or_default();
        reconnects.sort_unstable();
        let recorded_errors = shared.errors.lock().map(|e| e.clone()).unwrap_or_default();
        let mut connect_start_offsets = shared
            .connect_start_offsets_ns
            .lock()
            .map(|offsets| offsets.clone())
            .unwrap_or_default();
        let connect_start_proof =
            ConnectStartProof::from_offsets(handles.len(), &mut connect_start_offsets);
        let endpoint_source_addresses = endpoint_source_addresses_json(source_addresses);
        let reconnect_total_ms: u64 = reconnects.iter().copied().sum();
        let reconnect_mean_ms = if reconnects.is_empty() {
            None
        } else {
            Some(reconnect_total_ms as f64 / reconnects.len() as f64)
        };
        Collected {
            accepts,
            reconnects,
            recorded_errors,
            connect_start_proof,
            endpoint_source_addresses,
            reconnect_total_ms,
            reconnect_mean_ms,
        }
    }

    fn host_udp_field(&self) -> String {
        let options = self.options;
        let shared = &self.setup.shared;
        let host_udp_samples = &self.setup.host_udp_samples;
        let shards_at_steady = &self.steady.shards_at_steady;
        let shards_at_idle = &self.idle.shards_at_idle;
        let anchored = self.anchored;
        // Which datagram read path this generator's wtransport drivers actually
        // used, so a paired campaign arm cannot be mislabeled by its environment.
        format!(
            "\"datagramDriver\":{},{}{}",
            datagram_driver_json(wtransport::datagram_driver_stats()),
            host_udp_json(options.diagnostic_host_udp, host_udp_samples)
                .map(|json| format!("\"hostUdp\":{json},"))
                .unwrap_or_default(),
            // Sharded arms only: absent from every steady-path report.
            if options.arms_enabled() {
                format!(
                    "\"arms\":{},",
                    arms_json(
                        options,
                        shared,
                        ArmsSnapshots {
                            steady_entry: shards_at_steady.as_deref(),
                            storm_end: anchored.shards_at_storm_end.as_deref(),
                            idle: shards_at_idle.as_deref(),
                        },
                        anchored,
                    )
                )
            } else {
                String::new()
            }
        )
    }

    fn head_json(&self, collected: &Collected) -> String {
        let options = self.options;
        let shared = &self.setup.shared;
        let active_workload_sessions = self.setup.active_workload_sessions;
        let started_at_iso = self.started_at_iso;
        let pre_registration_sha256 = self.pre_registration_sha256;
        let connect_wall = self.connect.connect_wall;
        let connect_timed_out = self.connect.connect_timed_out;
        let storm_ran = self.storm_ran;
        let Collected {
            accepts,
            reconnects,
            connect_start_proof,
            reconnect_total_ms,
            reconnect_mean_ms,
            ..
        } = collected;
        let (reconnect_total_ms, reconnect_mean_ms) = (*reconnect_total_ms, *reconnect_mean_ms);
        format!(
            concat!(
                "{{",
                "\"schema\":\"mmo-client/2\",",
                "\"startedAt\":{},",
                "\"preRegistration\":{{\"id\":\"{}\",\"path\":\"{}\",\"sha256\":{}}},",
                "\"role\":\"{}\",",
                "\"staggerSends\":{},",
                "\"sessionsRequested\":{},",
                "\"activeWorkloadSessions\":{},",
                "\"sessionsOk\":{},",
                "\"sessionsErr\":{},",
                "\"sessionsLost\":{},",
                "\"connectWallSec\":{:.3},",
                "\"connectTimedOut\":{},",
                "\"connectConcurrency\":{},",
                "\"connectRatePerSec\":{},",
                "\"connectStarts\":{},",
                "\"acceptMs\":{{\"p50\":{},\"p90\":{},\"p99\":{},\"max\":{}}},",
                "\"storm\":{{\"concurrency\":{},\"cohort\":{},\"ran\":{},\"windowSec\":{},\"reconnectOk\":{},\"reconnectErr\":{},\"reconnectTotalMs\":{},\"reconnectMeanMs\":{},\"reconnectMs\":{{\"p50\":{},\"p90\":{},\"p99\":{},\"max\":{}}}}},",
            ),
            json_string(Some(started_at_iso)),
            G6_CLOSEOUT_SPEC_ID,
            G6_CLOSEOUT_SPEC_PATH,
            json_string(Some(pre_registration_sha256.as_str())),
            options.role.as_str(),
            options.stagger_sends,
            options.sessions,
            active_workload_sessions,
            shared.sessions.ok.load(Ordering::Relaxed),
            shared.sessions.err.load(Ordering::Relaxed),
            shared.sessions.lost.load(Ordering::Relaxed),
            connect_wall.as_secs_f64(),
            connect_timed_out,
            options.connect_concurrency,
            options.connect_rate_per_sec,
            connect_start_proof.to_json(),
            json_u64(percentile(accepts, 0.50)),
            json_u64(percentile(accepts, 0.90)),
            json_u64(percentile(accepts, 0.99)),
            json_u64(accepts.last().copied()),
            if options.storm_concurrency == 0 {
                "null".to_string()
            } else {
                options.storm_concurrency.to_string()
            },
            options.storm_cohort,
            storm_ran,
            options.storm_window.as_secs(),
            shared.sessions.reconnect_ok.load(Ordering::Relaxed),
            shared.sessions.reconnect_err.load(Ordering::Relaxed),
            reconnect_total_ms,
            json_num(reconnect_mean_ms),
            json_u64(percentile(reconnects, 0.50)),
            json_u64(percentile(reconnects, 0.90)),
            json_u64(percentile(reconnects, 0.99)),
            json_u64(reconnects.last().copied()),
        )
    }

    fn mid_json(&self, collected: &Collected) -> String {
        let options = self.options;
        let shared = &self.setup.shared;
        let distinct_source_ips = self.setup.distinct_source_ips;
        let endpoint_source_addresses = &collected.endpoint_source_addresses;
        let phase_barrier = &self.steady.phase_barrier;
        let SteadyReadings {
            quic_before_steady,
            quic_after_steady,
            cpu_before_steady,
            cpu_after_steady,
            rss_before_steady,
            rss_after_steady,
            quic_after_connect,
            ..
        } = *self.steady;
        let IdleReadings {
            quic_after_drive,
            cpu_after_drive,
            cpu_after_idle,
            rss_drive,
            rss_idle,
            ..
        } = *self.idle;
        let (cpu0, cpu_after_connect) = (self.connect.cpu0, self.connect.cpu_after_connect);
        let window_ms = |from: Option<f64>, to: Option<f64>| match (from, to) {
            (Some(a), Some(b)) => Some(b - a),
            _ => None,
        };
        format!(
            concat!(
                "\"phaseBarrier\":{},",
                "\"qos\":{},",
                "\"windows\":{{\"steady\":{},\"steadyDrain\":{},\"stormSurvivors\":{}}},",
                "\"lifetime\":{},",
                "\"quicSteady\":{},",
                "\"quicDrive\":{},",
                "\"client\":{{\"rssMbSteady\":{},\"rssMbDrive\":{},\"rssMbIdle\":{},\"cpuMsConnect\":{},\"cpuMsSteady\":{},\"cpuMsDrive\":{},\"cpuMsIdle\":{},\"endpoints\":{},\"distinctSourceIps\":{},\"endpointSourceAddresses\":[{}]}},",
            ),
            phase_barrier
                .as_ref()
                .map(PhaseBarrierProof::to_json)
                .unwrap_or_else(|| "null".to_string()),
            thread_qos::report_json(),
            shared.steady.to_json(),
            shared.steady_drain.to_json(),
            shared.storm_survivors.to_json(),
            shared.lifetime.to_json(),
            quic_after_steady.delta(&quic_before_steady).to_json(),
            quic_after_drive.delta(&quic_after_connect).to_json(),
            json_num(rss_after_steady.or(rss_before_steady)),
            json_num(rss_drive),
            json_num(rss_idle),
            json_num(window_ms(cpu0, cpu_after_connect)),
            json_num(window_ms(cpu_before_steady, cpu_after_steady)),
            json_num(window_ms(cpu_after_connect, cpu_after_drive)),
            json_num(window_ms(cpu_after_drive, cpu_after_idle)),
            options.endpoints,
            distinct_source_ips,
            endpoint_source_addresses,
        )
    }

    fn tail_json(&self, collected: &Collected, host_udp_field: String) -> String {
        let options = self.options;
        let active_workload_sessions = self.setup.active_workload_sessions;
        let recorded_errors = &collected.recorded_errors;
        format!(
            concat!(
                "\"config\":{{\"sendIntervalMs\":{},\"actionEvery\":{},\"payloadBytes\":{},\"steadySec\":{},\"drainMs\":{},\"stormWindowSec\":{},\"postStormSec\":{},\"idleSec\":{},\"passiveClassificationSettleMs\":{},\"fixedSourcePortBase\":{},\"bindDefault\":{}}},",
                "{}",
                "\"connectErrorsSample\":[{}]",
                "}}"
            ),
            options.send_interval.as_millis(),
            options.action_every,
            options.payload_bytes,
            options.steady.as_secs(),
            options.drain.as_millis(),
            options.storm_window.as_secs(),
            options.post_storm.as_secs(),
            options.idle.as_secs(),
            if active_workload_sessions < options.sessions {
                PASSIVE_CLASSIFICATION_SETTLE.as_millis()
            } else {
                0
            },
            options
                .fixed_source_port_base
                .map(|port| port.to_string())
                .unwrap_or_else(|| "null".to_string()),
            options.bind_default,
            host_udp_field,
            recorded_errors
                .iter()
                .map(|e| format!("\"{}\"", escape(e)))
                .collect::<Vec<_>>()
                .join(",")
        )
    }
}
