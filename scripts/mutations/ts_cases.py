"""Finite membership and rotation probes for the JavaScript scheduling loops."""

TARGETS = {
    275: ("packages/webtransport/src/native/recv/read-group-diag.ts", None,
          "!sinks.has(key) && !feeding.has(key)"),
    722: ("packages/webtransport/src/shared/send-scheduler.ts",
          "if (idx >= 0) order.splice(idx, 1);", "idx >= 0"),
}

ADDON = {
    275: ("native/recv/native-read-group.test.ts",
          "admits a key only after both sink and feeder release it",
          ["error: both owners retain key 7", "Expected: false", "Received: true"]),
    722: ("cross-engine/w3c-facade-conformance.test.ts",
          "retires the drained group without skipping its successor",
          ["error: drained group must leave the rotation", "+   7,"]),
}

# Only injected into the disposable Bun test tree, never the published modules.
HELPER = r"""
import { appendFileSync as recordProbe } from "node:fs";
function mutationProbe(id: number, value: boolean): boolean {
    if (process.env.WT_PROBE_ID !== String(id)) return value;
    const inverted = process.env.WT_PROBE_INVERT === "1";
    recordProbe(process.env.WT_PROBE_TRACE!, `${id} ${inverted} ${value}\n`);
    return inverted ? !value : value;
}
"""


def instrument(work, ids):
    for number in ids:
        path, context, expression = TARGETS[number]
        file = work / path
        text = file.read_text()
        anchor = context or expression
        if text.count(anchor) != 1 or anchor.count(expression) != 1:
            raise ValueError(f"{number}: ambiguous or missing target in {path}")
        replacement = anchor.replace(expression, f"mutationProbe({number}, {expression})")
        file.write_text(text.replace(anchor, replacement) + HELPER)
