# webtransport-bun docs

Production-focused WebTransport for Bun, Node, and Deno with in-process server/client support, datagrams, streams, and operational guardrails.

## Start here

- Project overview and positioning: [`README`](https://github.com/vmeansdev/webtransport-bun/blob/main/README.md)
- Docs portal (role-based paths): [`START_HERE.md`](START_HERE.md)
- Quickstart code paths: [`GETTING_STARTED.md`](GETTING_STARTED.md)
- Upgrading from 0.3.x: [`MIGRATION_0.3_TO_1.0.md`](MIGRATION_0.3_TO_1.0.md)

## Key docs

- API contract: [`SPEC.md`](SPEC.md)
- Architecture: [`ARCHITECTURE.md`](ARCHITECTURE.md)
- Operations and runbooks: [`OPERATIONS.md`](OPERATIONS.md)
- Scenario guides (games, media rooms, streaming, broadcast, churn, RPC, scale-out): [`scenarios/README.md`](scenarios/README.md)
- Measured capacity and latency: [`CAPACITY.md`](CAPACITY.md)
- Routing by connection ID: [`quic-lb.md`](quic-lb.md)
- Testing and gates: [`TESTPLAN.md`](TESTPLAN.md)
- CI/release: [`CI.md`](CI.md)
- Compatibility policy: [`COMPATIBILITY.md`](COMPATIBILITY.md)

## Examples

- Echo playground (browser + runtime): `examples/echo-playground`
- Compose collaboration room: `examples/compose-collab`
- QUIC-LB CID steering (reference eBPF, not a shipped component): `examples/quic-lb`
- Scenario examples, one per guide: `examples/scenarios`
