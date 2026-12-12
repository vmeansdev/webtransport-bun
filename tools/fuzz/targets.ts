export const cargoFuzzTargets = [
	{
		name: "h3_frames",
		corpus: "h3",
		seeds: ["oversized-frame.bin", "truncated-settings.bin"],
	},
	{ name: "qpack_huffman", corpus: "qpack", seeds: ["all-continuations.bin"] },
	{ name: "der_metadata", corpus: "der", seeds: ["invalid-cert.der"] },
	{
		name: "cert_pin_policy",
		corpus: "pin",
		seeds: ["valid-p256-midwindow.bin"],
	},
	{ name: "handle_allocator", corpus: "handle", seeds: ["exhaustion.bin"] },
	{
		name: "endpoint_event_dispatch",
		corpus: "event",
		seeds: ["unknown-tag.bin"],
	},
	{ name: "event_encode", corpus: "bridge", seeds: ["handle-boundaries.bin"] },
	{ name: "limit_arithmetic", corpus: "limits", seeds: ["plus-one.json"] },
] as const;
