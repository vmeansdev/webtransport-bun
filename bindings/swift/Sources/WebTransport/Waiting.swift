import WebTransportBindings

extension WebTransportBindings.Operation {
    /// Waits for the operation and takes what it gives. When the task is
    /// cancelled the operation is too, and what it had received goes to the
    /// next one of its kind.
    func result<Value>(
        _ take: (WebTransportBindings.Operation) throws -> Value
    ) async throws -> Value {
        if !isDone() {
            await withTaskCancellationHandler {
                await wait()
            } onCancel: {
                cancel()
            }
        }
        do {
            return try take(self)
        } catch WebTransportError.Cancelled {
            throw CancellationError()
        }
    }
}

/// A sequence that ends when `next` gives nothing. A cancelled loop throws
/// `CancellationError`.
public struct Incoming<Element: Sendable>: AsyncSequence, Sendable {
    let take: @Sendable () async throws -> Element?

    public struct AsyncIterator: AsyncIteratorProtocol {
        let take: @Sendable () async throws -> Element?

        public mutating func next() async throws -> Element? {
            try await take()
        }
    }

    public func makeAsyncIterator() -> AsyncIterator {
        AsyncIterator(take: take)
    }
}

func milliseconds(_ duration: Duration) -> UInt32 {
    let (seconds, attoseconds) = duration.components
    let whole = Double(seconds) * 1000 + Double(attoseconds) / 1e15
    return UInt32(min(max(whole.rounded(), 0), Double(UInt32.max)))
}
