# webtransport-native

WebTransport over HTTP/3 for asyncio, for servers and clients. It is a thin layer over the
Rust core of [webtransport-bun](https://github.com/vmeansdev/webtransport-bun). Versions
`0.x` may change in any release.

```python
import asyncio
from webtransport_native import ServerConfig, listen


async def main() -> None:
    config = ServerConfig(host="127.0.0.1", port=4433, self_signed=True)
    async with await listen(config) as server:
        async for request in server.requests():
            session = await request.accept()
            async for stream in session.streams():
                async with stream:
                    async for part in stream:
                        await stream.write(part)


asyncio.run(main())
```

```python
from webtransport_native import ClientConfig, Trust, connect

config = ClientConfig(trust=Trust.INSECURE())  # for that self-signed certificate only
async with await connect("https://127.0.0.1:4433/", config) as session:
    stream = await session.open_stream()
    await stream.write(b"hello")
    print(await stream.read())
```

- Every wait can be cancelled, also with `asyncio.timeout`. A cancelled receive loses nothing:
  the next one gets it. A write that is cancelled halfway resets its stream.
- Every failure is a `WebTransportError` with a class for its kind, such as
  `WebTransportError.StreamReset`, whose `code` is the peer's.
- A process has one engine that `connect` and `listen` share. To end it in order, use your
  own: `async with Engine() as engine`.
- An engine's servers share two threads. `Engine(server_threads=4)` changes that; the
  operations guide says under "Native server threads" when it helps.

What the limits, timeouts and defaults mean is in the project's
[operations guide](https://github.com/vmeansdev/webtransport-bun/blob/main/docs/OPERATIONS.md).
