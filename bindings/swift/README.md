# WebTransport for Swift

WebTransport over HTTP/3 for iOS 16 and macOS 13 and later, for clients and servers. It is a
thin layer over the Rust core of
[webtransport-bun](https://github.com/vmeansdev/webtransport-bun). Versions `0.x` may change in
any release.

Unpack the archive next to your app and add it as a local package:

```swift
.package(path: "../WebTransport")
```

```swift
import WebTransport

let engine = try WebTransportEngine()
let session = try await engine.connect(to: "https://example.com/chat")

let stream = try await session.openStream()
try await stream.write(Data("hello".utf8))
try await stream.finish()
for try await part in stream.incoming {
    print(part.count)
}

for try await batch in session.datagramBatches {
    batch.forEach(handle)
}
```

- Cancelling a task ends what it waits for with `CancellationError`. A cancelled receive loses
  nothing: the next one gets it. A write that is cancelled halfway resets its stream.
- Every failure is a `WebTransportError` with a case for its kind, such as
  `.StreamReset(code:reason:)`.
- A session closes, and a stream is reset, when nothing refers to it any more. Keep the
  session while you use its streams.
- By default the system judges a server's certificate, as for `URLSession`. `Trust` has the
  other ways: `.authorities(pem:)` adds your own authorities and `.pinned(hashes:)` takes
  short-lived certificates by their hash, as browsers do.
- An engine's servers share two threads. `WebTransportEngine(serverThreads: 4)` changes that;
  the operations guide says under "Native server threads" when it helps.
- iOS suspends an app in the background and its connections time out. Connect again when it
  comes back.

What the limits, timeouts and defaults mean is in the project's
[operations guide](https://github.com/vmeansdev/webtransport-bun/blob/main/docs/OPERATIONS.md).
