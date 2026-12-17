"""Focused probes for scheduling, stream accounting and child completion."""

SRC = "packages/webtransport/src/"
STATS = "cross-engine/facade-stream-stats.test.ts"
ATTEMPT = "repo-gates/internal-test-parallel.test.ts"
WRITE = (STATS, "failed underlying writes never increment bytesWritten", ["only accepted writes count"])
TARGETS = {
    1603: ("scripts/test-attempt.ts", None, "!outDone || !errDone || !claim()"),
    1604: ("scripts/test-attempt.ts", None, "!errDone || !claim()"),
    1605: ("scripts/test-attempt.ts", "function complete() {\n\t\t\tif (exit === undefined || ", "exit === undefined"),
    1606: (SRC + "shared/receive-progress.ts", None, "this.delivered(Math.max(0, this.#queued - left));"),
    1701: (SRC + "native/facade/web-streams-node.ts", None, "size !== null && size < 0 ? -length : size"),
    1607: (SRC + "wasm/facade/wt-streams.ts", None, "const handover: CapturedWasmChunk[] = pending.splice(0);"),
    1608: (SRC + "native/facade/web-streams-node-writable.ts", None, "throw toWebTransportError(err, strictW3CErrors);"),
    1609: (SRC + "wasm/facade/wt-writable.ts", "await stream.writeAll(bytes);\n\t\t\t\t\t} catch (error) {\n\t\t\t\t\t\tthrow named(error);", "throw named(error);"),
    1610: (SRC + "shared/send-scheduler.ts", None, "task.run().then(task.resolve, task.reject);"),
    275: ("packages/webtransport/src/native/recv/read-group-diag.ts", None,
          "!sinks.has(key) && !feeding.has(key)"),
    722: ("packages/webtransport/src/shared/send-rotation.ts",
          "if (idx >= 0) order.splice(idx, 1);", "idx >= 0"),
}

ADDON = {
    1701: ("unit/bridge-contracts.test.ts", "Node fallback excludes queued bytes after a pending reader releases its lock", ["released reader received no bytes"]),
    **{n: (ATTEMPT, f"successful attempt waits for final {last}", [f"premature completion before {last}"])
       for n, last in enumerate(("stdout", "stderr", "exit"), 1603)},
    1606: ("unit/bridge-contracts.test.ts", "Node fallback forwards bytes, reports read sizes and closes at EOF", ["fallback delivery count"]),
    1607: ("wasm/facade/wasm-sink-chunking.test.ts", "sink receives buffered bytes then one EOF with split FIN=true", ["sink frames are not Web reads"]),
    1608: WRITE,
    1609: WRITE,
    1610: (STATS, "in-flight dispatch stays pending exactly once while later work changes priority", ["dispatch must start once"]),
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
    # The stdout anchor contains the stderr guard. Instrument it first.
    for number in sorted(ids):
        path, context, expression = TARGETS[number]
        file = work / path
        text = file.read_text()
        anchor = context or expression
        if text.count(anchor) != 1 or anchor.count(expression) != 1:
            raise ValueError(f"{number}: ambiguous or missing target in {path}")
        active = f"mutationProbe({number}, false)"
        if number in (1603, 1604, 1605):
            condition = expression.split(" ||")[0]
            replacement = anchor.replace(condition, f"({condition} && !{active})", 1)
        elif number == 1701:
            replacement = anchor.replace("? -length", f"? ({active} ? 0 : -length)")
        elif number == 1606:
            replacement = f"if (!{active}) {{ {anchor} }}"
        elif number == 1607:
            replacement = anchor + f" if ({active}) for (const chunk of handover) stats.delivered(chunk.data.byteLength);"
        elif number in (1608, 1609):
            replacement = anchor.replace(expression, f"if ({active}) progress.bytesWritten += length; " + expression)
        elif number == 1610:
            # Replay a handed-off write only when its own priority changes.
            # Ordinary dispatch and unrelated policy changes remain untouched.
            setter = "reprioritize(policy: SendPolicy) {"
            if text.count(setter) != 1:
                raise ValueError("ambiguous or missing priority change")
            text = text.replace(setter, setter + f" if ({active}) void dispatched.get(policy)?.();")
            text += "\nconst dispatched = new WeakMap<SendPolicy, ScheduledTask['run']>();\n"
            replacement = "dispatched.set(task.policy, task.run); " + anchor
        else:
            replacement = anchor.replace(expression, f"mutationProbe({number}, {expression})")
        file.write_text(text.replace(anchor, replacement) + ("" if HELPER in text else HELPER))
