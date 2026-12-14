# Protocol edge cases

Expected behavior for protocol edge-case tests:

## Peer stops or resets a stream

- A peer that stops reading sends STOP_SENDING. Once the writer observes it, writes fail with `E_STOP_SENDING`.
- A peer that aborts its send direction sends RESET_STREAM. The reader receives `E_STREAM_RESET`. The reverse direction can remain open.
- A session ending without a prior stream error has its own outcome, `E_SESSION_CLOSED`.

## Half-close (FIN)
- One direction closed while other remains active: connection stays open until both sides close or idle timeout

## stopSending / reset codes
- stopSending(code): receiver signals it will not read more; sender should stop writing
- reset(code): sender aborts stream; receiver gets error with code
- Codes must propagate through JS API

## Idle timeout
- See docs/OPERATIONS.md "Idle timeout behavior"
