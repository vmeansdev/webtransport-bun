"""Instrument endpoint-pool production decisions in the disposable mutation snapshot."""
from pathlib import Path
import json

CASES = [{'id': 5565, 'site': '1', 'path': 'crates/core/src/client_pool.rs', 'original': 'ca_pem.map(|pem| Sha256::digest(pem.as_bytes()).into())', 'mutant': 'ca_pem.map(|pem| { let mut h: [u8;32] = Sha256::digest(pem.as_bytes()).into(); h[0] ^= 1; h })', 'test': 'client_pool::tests::pool_key_keeps_trust_domains_separate', 'diagnostic': 'left == right'}, {'id': 5566, 'site': '2', 'path': 'crates/core/src/client_pool.rs', 'original': 'ca_pem.map(|pem| Sha256::digest(pem.as_bytes()).into())', 'mutant': 'ca_pem.map(|_| [213, 249, 184, 142, 30, 39, 207, 250, 238, 22, 159, 32, 60, 245, 83, 113, 79, 173, 239, 49, 106, 123, 54, 99, 27, 110, 51, 157, 146, 252, 189, 138])', 'test': 'client_pool::tests::pool_key_keeps_trust_domains_separate', 'diagnostic': 'left != right'}, {'id': 5567, 'site': '3', 'path': 'crates/core/src/client_pool.rs', 'original': 'ca_pem.map(|pem| Sha256::digest(pem.as_bytes()).into())', 'mutant': 'Some(Sha256::digest(ca_pem.unwrap_or("ca-a").as_bytes()).into())', 'test': 'client_pool::tests::pool_key_keeps_trust_domains_separate', 'diagnostic': 'left != right'}, {'id': 5568, 'site': '4', 'path': 'crates/core/src/client_pool.rs', 'original': '#[derive(Clone, Debug, Hash, Eq, PartialEq)]\npub(crate) struct PoolKey {\n    pub scheme: String,\n    pub host: String,\n    pub port: u16,\n    pub sni: Option<String>,\n    pub insecure_skip_verify: bool,\n    pub has_pinned_hashes: bool,\n    pub ca_pem_fingerprint: Option<[u8; 32]>,\n    pub require_unreliable: bool,\n    pub(crate) congestion: crate::client::CongestionControlMode,\n    pub shape: EndpointShape,\n}\n\n', 'mutant': '#[derive(Clone, Debug, Hash)]\npub(crate) struct PoolKey {\n    pub scheme: String,\n    pub host: String,\n    pub port: u16,\n    pub sni: Option<String>,\n    pub insecure_skip_verify: bool,\n    pub has_pinned_hashes: bool,\n    pub ca_pem_fingerprint: Option<[u8; 32]>,\n    pub require_unreliable: bool,\n    pub(crate) congestion: crate::client::CongestionControlMode,\n    pub shape: EndpointShape,\n}\n\nimpl PartialEq for PoolKey { fn eq(&self, other: &Self) -> bool { self.scheme == other.scheme && self.host == other.host && self.port == other.port && self.sni == other.sni && self.insecure_skip_verify == other.insecure_skip_verify && self.ca_pem_fingerprint == other.ca_pem_fingerprint && self.require_unreliable == other.require_unreliable && self.congestion == other.congestion && self.shape == other.shape } }\nimpl Eq for PoolKey {}\n', 'test': 'client_pool::tests::pool_key_keeps_trust_domains_separate', 'diagnostic': 'left != right'}, {'id': 5569, 'site': '5', 'path': 'crates/core/src/client_pool.rs', 'original': '#[derive(Clone, Debug, Hash, Eq, PartialEq)]\npub(crate) struct PoolKey {\n    pub scheme: String,\n    pub host: String,\n    pub port: u16,\n    pub sni: Option<String>,\n    pub insecure_skip_verify: bool,\n    pub has_pinned_hashes: bool,\n    pub ca_pem_fingerprint: Option<[u8; 32]>,\n    pub require_unreliable: bool,\n    pub(crate) congestion: crate::client::CongestionControlMode,\n    pub shape: EndpointShape,\n}\n\n', 'mutant': '#[derive(Clone, Debug, Hash)]\npub(crate) struct PoolKey {\n    pub scheme: String,\n    pub host: String,\n    pub port: u16,\n    pub sni: Option<String>,\n    pub insecure_skip_verify: bool,\n    pub has_pinned_hashes: bool,\n    pub ca_pem_fingerprint: Option<[u8; 32]>,\n    pub require_unreliable: bool,\n    pub(crate) congestion: crate::client::CongestionControlMode,\n    pub shape: EndpointShape,\n}\n\nimpl PartialEq for PoolKey { fn eq(&self, other: &Self) -> bool { self.scheme == other.scheme && self.host == other.host && self.port == other.port && self.sni == other.sni && self.has_pinned_hashes == other.has_pinned_hashes && self.ca_pem_fingerprint == other.ca_pem_fingerprint && self.require_unreliable == other.require_unreliable && self.congestion == other.congestion && self.shape == other.shape } }\nimpl Eq for PoolKey {}\n', 'test': 'client_pool::tests::pool_key_keeps_trust_domains_separate', 'diagnostic': 'left != right'}, {'id': 5570, 'site': '6/idle_timeout_ms', 'path': 'crates/core/src/client_pool.rs', 'original': 'idle_timeout_ms,\n            keep_alive_ms:', 'mutant': 'idle_timeout_ms: 30_000,\n            keep_alive_ms:', 'test': 'client_pool::tests::pool_key_separates_every_endpoint_shaping_option', 'diagnostic': 'must separate pooled endpoints'}, {'id': 5571, 'site': '6/keep_alive_ms', 'path': 'crates/core/src/client_pool.rs', 'original': 'crate::client::effective_keep_alive_ms(\n                idle_timeout_ms,\n                keep_alive_interval_ms,\n            )', 'mutant': '10_000', 'test': 'client_pool::tests::pool_key_separates_every_endpoint_shaping_option', 'diagnostic': 'must separate pooled endpoints'}, {'id': 5572, 'site': '6/qpack_max_table_capacity', 'path': 'crates/core/src/client_pool.rs', 'original': 'qpack_max_table_capacity,', 'mutant': 'qpack_max_table_capacity: 0,', 'test': 'client_pool::tests::pool_key_separates_every_endpoint_shaping_option', 'diagnostic': 'must separate pooled endpoints'}, {'id': 5573, 'site': '6/stream_receive_window', 'path': 'crates/core/src/client_pool.rs', 'original': 'stream_receive_window: memory.stream_receive_window.get()', 'mutant': 'stream_receive_window: 262144', 'test': 'client_pool::tests::pool_key_separates_every_endpoint_shaping_option', 'diagnostic': 'must separate pooled endpoints'}, {'id': 5574, 'site': '6/receive_window', 'path': 'crates/core/src/client_pool.rs', 'original': 'receive_window: memory.receive_window.get()', 'mutant': 'receive_window: 2097152', 'test': 'client_pool::tests::pool_key_separates_every_endpoint_shaping_option', 'diagnostic': 'must separate pooled endpoints'}, {'id': 5575, 'site': '6/send_window', 'path': 'crates/core/src/client_pool.rs', 'original': 'send_window: memory.send_window.get()', 'mutant': 'send_window: 2097152', 'test': 'client_pool::tests::pool_key_separates_every_endpoint_shaping_option', 'diagnostic': 'must separate pooled endpoints'}, {'id': 5576, 'site': '6/max_bidi_streams', 'path': 'crates/core/src/client_pool.rs', 'original': 'crate::limits::quinn_stream_cap(limits.max_streams_per_session_bidi)', 'mutant': '216', 'test': 'client_pool::tests::pool_key_separates_every_endpoint_shaping_option', 'diagnostic': 'must separate pooled endpoints'}, {'id': 5577, 'site': '6/max_uni_streams', 'path': 'crates/core/src/client_pool.rs', 'original': 'crate::limits::quinn_stream_cap(limits.max_streams_per_session_uni)', 'mutant': '216', 'test': 'client_pool::tests::pool_key_separates_every_endpoint_shaping_option', 'diagnostic': 'must separate pooled endpoints'}, {'id': 5578, 'site': '7', 'path': 'crates/core/src/transport_memory.rs', 'original': 'limits\n                .stream_receive_window\n                .unwrap_or(limits.max_queued_bytes_per_stream)', 'mutant': 'limits.stream_receive_window.unwrap_or(1)', 'test': 'client_pool::tests::pool_key_shares_equivalent_effective_settings', 'diagnostic': 'left == right'}, {'id': 5579, 'site': '8', 'path': 'crates/core/src/client_pool.rs', 'original': '#[derive(Clone, Debug, Hash, Eq, PartialEq)]\npub(crate) struct EndpointShape {\n    pub idle_timeout_ms: u64,\n    /// Keep-alive actually applied: 0 when idle is unbounded or the clamped\n    /// value is 0.\n    pub keep_alive_ms: u64,\n    pub qpack_max_table_capacity: u64,\n    pub stream_receive_window: u64,\n    pub receive_window: u64,\n    pub send_window: u64,\n    pub datagram_receive_buffer: Option<usize>,\n    pub datagram_send_buffer: Option<usize>,\n    /// QUIC stream caps as quinn sees them (`quinn_stream_cap`).\n    pub max_bidi_streams: u64,\n    pub max_uni_streams: u64,\n}\n\n', 'mutant': '#[derive(Clone, Debug, Hash)]\npub(crate) struct EndpointShape {\n    raw_explicit: bool,\n    pub idle_timeout_ms: u64,\n    /// Keep-alive actually applied: 0 when idle is unbounded or the clamped\n    /// value is 0.\n    pub keep_alive_ms: u64,\n    pub qpack_max_table_capacity: u64,\n    pub stream_receive_window: u64,\n    pub receive_window: u64,\n    pub send_window: u64,\n    pub datagram_receive_buffer: Option<usize>,\n    pub datagram_send_buffer: Option<usize>,\n    /// QUIC stream caps as quinn sees them (`quinn_stream_cap`).\n    pub max_bidi_streams: u64,\n    pub max_uni_streams: u64,\n}\n\nimpl PartialEq for EndpointShape { fn eq(&self, other: &Self) -> bool { self.idle_timeout_ms == other.idle_timeout_ms && self.keep_alive_ms == other.keep_alive_ms && self.qpack_max_table_capacity == other.qpack_max_table_capacity && self.stream_receive_window == other.stream_receive_window && self.receive_window == other.receive_window && self.send_window == other.send_window && self.datagram_receive_buffer == other.datagram_receive_buffer && self.datagram_send_buffer == other.datagram_send_buffer && self.max_bidi_streams == other.max_bidi_streams && self.max_uni_streams == other.max_uni_streams } }\nimpl Eq for EndpointShape {}\n', 'test': 'client_pool::tests::pool_key_shares_equivalent_effective_settings', 'diagnostic': 'left == right', 'extra_replacement': ['Self {\n            idle_timeout_ms,', 'Self {\n            raw_explicit: limits.stream_receive_window.is_some(),\n            idle_timeout_ms,']}, {'id': 5580, 'site': '9', 'path': 'crates/core/src/limits.rs', 'original': 'limit.min(MAX_STREAMS_PER_SESSION_CEILING) + QUIC_STREAM_HEADROOM', 'mutant': 'limit.saturating_add(QUIC_STREAM_HEADROOM)', 'test': 'client_pool::tests::pool_key_shares_equivalent_effective_settings', 'diagnostic': 'left == right'}, {'id': 5581, 'site': '10', 'path': 'crates/core/src/client/config.rs', 'original': 'keep_alive_interval_ms.min(idle_timeout_ms / 2)', 'mutant': 'keep_alive_interval_ms', 'test': 'client_pool::tests::pool_key_shares_equivalent_effective_settings', 'diagnostic': 'left == right'}, {'id': 5582, 'site': '11', 'path': 'crates/core/src/client/config.rs', 'original': 'if idle_timeout_ms == 0 {\n        0\n    } else {', 'mutant': 'if idle_timeout_ms == 0 {\n        keep_alive_interval_ms\n    } else {', 'test': 'client_pool::tests::pool_key_shares_equivalent_effective_settings', 'diagnostic': 'left == right'}, {'id': 5583, 'site': '12', 'path': 'crates/core/src/client_pool/manager.rs', 'original': 'guard.len() >= MAX_POOL_ENTRIES', 'mutant': 'guard.len() > MAX_POOL_ENTRIES', 'test': 'client_pool::tests::pool_admission_respects_both_caps_and_evicts_only_the_failed_identity', 'diagnostic': 'must refuse before allocation'}, {'id': 5584, 'site': '13', 'path': 'crates/core/src/client_pool/manager.rs', 'original': '(r < MAX_SESSIONS_PER_KEY).then_some(r + 1)', 'mutant': '(r <= MAX_SESSIONS_PER_KEY).then_some(r + 1)', 'test': 'client_pool::tests::pool_admission_respects_both_caps_and_evicts_only_the_failed_identity', 'diagnostic': 'left == right'}, {'id': 5585, 'site': '14', 'path': 'crates/core/src/client_pool/manager.rs', 'original': 'return Err(WtError::new(\n                            WtCode::ELimitExceeded,\n                            "max sessions per pool key".to_string(),\n                        ));', 'mutant': 'ent.active_refs.fetch_add(1, Ordering::SeqCst); return Err(WtError::new(\n                            WtCode::ELimitExceeded,\n                            "max sessions per pool key".to_string(),\n                        ));', 'test': 'client_pool::tests::pool_admission_respects_both_caps_and_evicts_only_the_failed_identity', 'diagnostic': 'left == right'}, {'id': 5586, 'site': '15', 'path': 'crates/core/src/client_pool/manager.rs', 'original': 'return Err(map_connecting_error(err));', 'mutant': 'if was_hit { return Err(WtError::from_wire("E_LIMIT_EXCEEDED: unrelated".to_string())); } return Err(map_connecting_error(err));', 'test': 'client_pool::tests::pool_admission_respects_both_caps_and_evicts_only_the_failed_identity', 'diagnostic': 'pooled hit must fail URL parsing'}, {'id': 5587, 'site': '16', 'path': 'crates/core/src/client_pool/manager.rs', 'original': 'self.counters.hits.fetch_add(1, Ordering::Relaxed);', 'mutant': 'self.counters.hits.fetch_add(0, Ordering::Relaxed);', 'test': 'client_pool::tests::pool_admission_respects_both_caps_and_evicts_only_the_failed_identity', 'diagnostic': 'left == right'}, {'id': 5588, 'site': '17', 'path': 'crates/core/src/client_pool/manager.rs', 'original': 'self.counters.hits.fetch_add(1, Ordering::Relaxed);', 'mutant': 'self.counters.hits.fetch_add(1, Ordering::Relaxed); self.counters.misses.fetch_add(1, Ordering::Relaxed);', 'test': 'client_pool::tests::pool_admission_respects_both_caps_and_evicts_only_the_failed_identity', 'diagnostic': 'left == right'}, {'id': 5589, 'site': '18', 'path': 'crates/core/src/client_pool/manager.rs', 'original': 'entry.active_refs.fetch_sub(1, Ordering::Relaxed);', 'mutant': 'entry.active_refs.fetch_sub(0, Ordering::Relaxed);', 'test': 'client_pool::tests::pool_admission_respects_both_caps_and_evicts_only_the_failed_identity', 'diagnostic': 'left == right'}, {'id': 5590, 'site': '19', 'path': 'crates/core/src/client_pool/manager.rs', 'original': 'if should_remove {', 'mutant': 'if should_remove && false {', 'test': 'client_pool::tests::pool_admission_respects_both_caps_and_evicts_only_the_failed_identity', 'diagnostic': 'contains_key'}, {'id': 5591, 'site': '20', 'path': 'crates/core/src/client_pool/manager.rs', 'original': 'return Err(map_connecting_error(err));', 'mutant': 'if !was_hit { return Err(WtError::from_wire("E_INTERNAL: unrelated".to_string())); } return Err(map_connecting_error(err));', 'test': 'client_pool::tests::pool_admission_respects_both_caps_and_evicts_only_the_failed_identity', 'diagnostic': 'pooled miss must fail URL parsing'}, {'id': 5592, 'site': '21', 'path': 'crates/core/src/client_pool/manager.rs', 'original': 'self.counters.misses.fetch_add(1, Ordering::Relaxed);', 'mutant': 'self.counters.misses.fetch_add(1, Ordering::Relaxed); self.counters.hits.fetch_add(1, Ordering::Relaxed);', 'test': 'client_pool::tests::pool_admission_respects_both_caps_and_evicts_only_the_failed_identity', 'diagnostic': 'left == right'}, {'id': 5593, 'site': '22', 'path': 'crates/core/src/client_pool/manager.rs', 'original': 'self.counters.misses.fetch_add(1, Ordering::Relaxed);', 'mutant': 'self.counters.misses.fetch_add(0, Ordering::Relaxed);', 'test': 'client_pool::tests::pool_admission_respects_both_caps_and_evicts_only_the_failed_identity', 'diagnostic': 'left == right'}, {'id': 5594, 'site': '23', 'path': 'crates/core/src/client_pool/manager.rs', 'original': 'self.release_failed_entry(&key, &entry);\n                return Err(map_connecting_error(err));', 'mutant': 'if was_hit { self.release_failed_entry(&key, &entry); }\n                return Err(map_connecting_error(err));', 'test': 'client_pool::tests::pool_admission_respects_both_caps_and_evicts_only_the_failed_identity', 'diagnostic': 'contains_key'}, {'id': 5595, 'site': '24', 'path': 'crates/core/src/client_pool/manager.rs', 'original': '.map(|current| Arc::ptr_eq(current, entry))', 'mutant': '.map(|_current| true)', 'test': 'client_pool::tests::pool_admission_respects_both_caps_and_evicts_only_the_failed_identity', 'diagnostic': 'no entry found for key'}, {'id': 5596, 'site': '25', 'path': 'crates/core/src/client_pool/manager.rs', 'original': 'if should_remove {', 'mutant': 'if !should_remove { if let Some(current) = guard.get(key) { current.active_refs.fetch_sub(1, Ordering::Relaxed); } } if should_remove {', 'test': 'client_pool::tests::pool_admission_respects_both_caps_and_evicts_only_the_failed_identity', 'diagnostic': 'left == right'}]

TARGETS = {r["id"]: (r["path"], None, r["original"]) for r in CASES}
RUST = {r["id"]: (r["test"], [r["diagnostic"]]) for r in CASES}


def prepare(work, ids):
    selected = set(ids) & TARGETS.keys()
    if not selected:
        return
    by_path = {}
    for r in CASES:
        if r["id"] in selected:
            by_path.setdefault(r["path"], []).append(r)
    for path, rows in by_path.items():
        p = work / path
        text = p.read_text()
        # PoolKey equality and EndpointShape hashing need structural changes.
        if path.endswith("client_pool.rs"):
            old = '#[derive(Clone, Debug, Hash, Eq, PartialEq)]\npub(crate) struct PoolKey {'
            if selected & {5568, 5569}:
                assert text.count(old) == 1
                text = text.replace(old, '#[derive(Clone, Debug, Hash)]\npub(crate) struct PoolKey {')
                fields = ['scheme','host','port','sni','insecure_skip_verify','has_pinned_hashes',
                          'ca_pem_fingerprint','require_unreliable','congestion','shape']
                checks = []
                for field in fields:
                    id = {'has_pinned_hashes':5568, 'insecure_skip_verify':5569}.get(field)
                    check = f'self.{field} == other.{field}'
                    if id in selected:
                        check = f'({check} || crate::mutation_probe({id}, false))'
                    checks.append(check)
                marker = '/// Everything applied once'
                assert text.count(marker) == 1
                text = text.replace(marker, 'impl PartialEq for PoolKey { fn eq(&self, other: &Self) -> bool { ' +
                    ' && '.join(checks) + ' } }\nimpl Eq for PoolKey {}\n\n' + marker)
            if 5579 in selected:
                old = '#[derive(Clone, Debug, Hash, Eq, PartialEq)]\npub(crate) struct EndpointShape {'
                assert text.count(old) == 1
                text = text.replace(old, '#[derive(Clone, Debug)]\npub(crate) struct EndpointShape {\n    raw_explicit: bool,')
                marker = 'impl EndpointShape {'
                fields = ['idle_timeout_ms','keep_alive_ms','qpack_max_table_capacity','stream_receive_window',
                          'receive_window','send_window','datagram_receive_buffer','datagram_send_buffer',
                          'max_bidi_streams','max_uni_streams']
                eq = ' && '.join(f'self.{f} == other.{f}' for f in fields)
                hashes = ' '.join(f'self.{f}.hash(state);' for f in fields)
                extra = ('impl PartialEq for EndpointShape { fn eq(&self, other:&Self)->bool { '+eq+
                         ' } } impl Eq for EndpointShape {}\n'
                         'impl std::hash::Hash for EndpointShape { fn hash<H:std::hash::Hasher>(&self,state:&mut H) { '+
                         'use std::hash::Hash; '+hashes+
                         ' if crate::mutation_probe(5579, false) { self.raw_explicit.hash(state); } } }\n')
                assert text.count(marker) == 1
                text = text.replace(marker, extra + marker)
                anchor = 'Self {\n            idle_timeout_ms,'
                assert text.count(anchor) == 1
                text = text.replace(anchor, 'Self {\n            raw_explicit: limits.stream_receive_window.is_some(),\n            idle_timeout_ms,')
        # Apply replacements simultaneously against the original text so shared anchors
        # can select independent branches.
        if path.endswith('client/config.rs'):
            old = 'if idle_timeout_ms == 0 {\n        0\n    } else {\n        keep_alive_interval_ms.min(idle_timeout_ms / 2)\n    }'
            assert text.count(old) == 1
            new = """if idle_timeout_ms == 0 {
                if crate::mutation_probe(5582, false) { keep_alive_interval_ms } else { 0 }
            } else if crate::mutation_probe(5581, false) {
                keep_alive_interval_ms
            } else { keep_alive_interval_ms.min(idle_timeout_ms / 2) }"""
            text = text.replace(old, new)
            rows = []
        if path.endswith('client_pool/manager.rs'):
            old = """self.release_failed_entry(&key, &entry);
                return Err(map_connecting_error(err));"""
            assert text.count(old) == 1
            new = """if !crate::mutation_probe(5594, false) || was_hit {
                self.release_failed_entry(&key, &entry);
            }
            if crate::mutation_probe(5586, false) && was_hit {
                return Err(WtError::from_wire("E_LIMIT_EXCEEDED: unrelated".to_string()));
            }
            if crate::mutation_probe(5591, false) && !was_hit {
                return Err(WtError::from_wire("E_INTERNAL: unrelated".to_string()));
            }
            return Err(map_connecting_error(err));"""
            text = text.replace(old, new)
            old = "if should_remove {"
            assert text.count(old) == 1
            text = text.replace(old, """if crate::mutation_probe(5596, false) && !should_remove {
                if let Some(current) = guard.get(key) { current.active_refs.fetch_sub(1, Ordering::Relaxed); }
            }
            if should_remove && !crate::mutation_probe(5590, false) {""")
            rows = [r for r in rows if r["id"] not in {5586,5591,5594,5590,5596}]
        groups = {}
        for r in rows:
            if r["id"] in {5568,5569,5579}:
                continue
            groups.setdefault(r["original"], []).append(r)
        replacements = []
        for index, (old, variants) in enumerate(groups.items()):
            assert text.count(old) == 1, (path, old)
            if path.endswith('client_pool/manager.rs') and old.startswith('.map('):
                expr = '.map(|current| crate::mutation_probe(5595, false) || Arc::ptr_eq(current, entry))'
            elif path.endswith('client_pool/manager.rs'):
                if old.endswith(';'):
                    # Statement replacements may contain early returns.
                    expr = old
                    for r in reversed(variants):
                        expr = f'if crate::mutation_probe({r["id"]}, false) {{ {r["mutant"]} }} else {{ {expr} }}'
                else:
                    expr = old
                    for r in reversed(variants):
                        expr = f'(if crate::mutation_probe({r["id"]}, false) {{ {r["mutant"]} }} else {{ {expr} }})'
            elif path.endswith('client_pool.rs') and old.startswith('idle_timeout_ms,'):
                r=variants[0]
                expr=old.replace('idle_timeout_ms,',f'idle_timeout_ms: if crate::mutation_probe({r["id"]}, false) {{ 30_000 }} else {{ idle_timeout_ms }},',1)
            elif path.endswith('client_pool.rs') and old.startswith('qpack_max_table_capacity,'):
                r=variants[0]
                expr=old.replace('qpack_max_table_capacity,',f'qpack_max_table_capacity: if crate::mutation_probe({r["id"]}, false) {{ 0 }} else {{ qpack_max_table_capacity }},',1)
            elif path.endswith('client_pool.rs') and ': memory.' in old:
                r=variants[0]; field,value=old.split(': ',1); _,mutant=r['mutant'].split(': ',1)
                expr=f'{field}: if crate::mutation_probe({r["id"]}, false) {{ {mutant} }} else {{ {value} }}'
            elif path.endswith('client_pool.rs') and old.startswith('crate::limits::quinn_stream_cap'):
                r=variants[0]
                expr=f'(if crate::mutation_probe({r["id"]}, false) {{ {r["mutant"]} }} else {{ {old} }})'
            elif path.endswith('client_pool.rs') and old.startswith('crate::client::effective_keep_alive_ms'):
                r=variants[0]
                expr=f'(if crate::mutation_probe({r["id"]}, false) {{ {r["mutant"]} }} else {{ {old} }})'
            elif path.endswith('client/config.rs') and old.startswith('if idle_timeout_ms'):
                r=variants[0]
                expr=f'(if crate::mutation_probe({r["id"]}, false) {{ {r["mutant"]} }} else {{ {old} }})'
            else:
                expr = old
                for r in reversed(variants):
                    expr = f'(if crate::mutation_probe({r["id"]}, false) {{ {r["mutant"]} }} else {{ {expr} }})'
            token = f"__POOL_REPLACEMENT_{index}__"
            text = text.replace(old, token)
            replacements.append((token, expr))
        for token, expr in replacements:
            text = text.replace(token, expr)
        p.write_text(text)
