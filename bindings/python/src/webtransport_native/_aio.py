"""The asyncio classes, over the operations of the generated module."""

from __future__ import annotations

import asyncio
import threading
from collections import deque
from collections.abc import AsyncIterator, Iterable, Mapping
from types import TracebackType
from typing import Optional

from . import _ffi

#: How long opening a stream waits for a free slot or the peer's credit.
OPEN_TIMEOUT = 30.0
_MOST_DATAGRAMS = 256


async def _done(operation: _ffi.Operation) -> _ffi.Operation:
    """Waits for it. A cancelled one keeps what it got for the next."""
    if not operation.is_done():
        try:
            await operation.wait()
        except asyncio.CancelledError:
            operation.cancel()
            raise
    return operation


def _ms(seconds: float) -> int:
    return min(max(round(seconds * 1000), 0), 0xFFFF_FFFF)


class Stream:
    """A stream in one or both directions.

    As a context manager it finishes sending at the end, or resets the stream
    if the block raised. One read and one write at a time.
    """

    def __init__(self, raw: _ffi.Stream) -> None:
        self._raw = raw

    @property
    def can_send(self) -> bool:
        return self._raw.can_send()

    @property
    def can_receive(self) -> bool:
        return self._raw.can_receive()

    async def read(self, max_bytes: int = 65536) -> bytes:
        """What is there, up to ``max_bytes``, or ``b""`` after the end."""
        return (await _done(self._raw.read(max_bytes))).take_bytes() or b""

    async def read_all(self, limit: int) -> bytes:
        """Everything up to the end. Raises if it is more than ``limit``."""
        parts, size = [], 0
        while part := await self.read(min(limit - size + 1, 1 << 20)):
            size += len(part)
            if size > limit:
                raise ValueError(f"the stream has more than {limit} bytes")
            parts.append(part)
        return b"".join(parts)

    def __aiter__(self) -> AsyncIterator[bytes]:
        return self._parts()

    async def _parts(self) -> AsyncIterator[bytes]:
        while part := await self.read():
            yield part

    async def write(self, data: bytes) -> None:
        """Queues the bytes, waiting for room. Cancelled halfway, it resets
        the stream."""
        (await _done(self._raw.write(data))).finish()

    async def finish(self) -> None:
        """Ends the sending side and waits until the peer has all of it."""
        (await _done(self._raw.finish())).finish()

    def reset(self, code: int = 0) -> None:
        """Drops what is not sent yet and tells the peer ``code``."""
        self._raw.reset(code)

    def stop_receiving(self, code: int = 0) -> None:
        """Asks the peer, with ``code``, to stop sending."""
        self._raw.stop_sending(code)

    async def __aenter__(self) -> Stream:
        return self

    async def __aexit__(
        self,
        kind: Optional[type[BaseException]],
        error: Optional[BaseException],
        trace: Optional[TracebackType],
    ) -> None:
        if self.can_send:
            if error is None:
                await self.finish()
            else:
                self.reset()
        if self.can_receive:
            self.stop_receiving()


class Session:
    """A session of a client or of a server. As a context manager it is closed
    at the end."""

    def __init__(self, raw: _ffi.Session) -> None:
        self._raw = raw
        self._datagrams: deque[bytes] = deque()

    @property
    def id(self) -> str:
        """What log records name the session by."""
        return self._raw.id()

    @property
    def peer(self) -> tuple[str, int]:
        return self._raw.peer_ip(), self._raw.peer_port()

    @property
    def zero_rtt(self) -> _ffi.ZeroRttState:
        return self._raw.zero_rtt()

    @property
    def is_closed(self) -> bool:
        return self._raw.is_closed()

    @property
    def max_datagram_size(self) -> int:
        """The largest datagram that can be sent now; 0 once it is closed."""
        return self._raw.max_datagram_size()

    async def open_stream(self, timeout: float = OPEN_TIMEOUT) -> Stream:
        """Opens a stream in both directions."""
        return await self._opened(self._raw.open_bidi(_ms(timeout)))

    async def open_uni_stream(self, timeout: float = OPEN_TIMEOUT) -> Stream:
        """Opens a stream that only sends."""
        return await self._opened(self._raw.open_uni(_ms(timeout)))

    async def _opened(self, opening: _ffi.Operation) -> Stream:
        stream = (await _done(opening)).take_stream()
        assert stream is not None
        return Stream(stream)

    async def accept_stream(self) -> Optional[Stream]:
        """The next stream of the peer in both directions, or ``None`` once
        the session is over."""
        stream = (await _done(self._raw.accept_bidi())).take_stream()
        return Stream(stream) if stream else None

    async def accept_uni_stream(self) -> Optional[Stream]:
        """The next stream that only the peer sends on."""
        stream = (await _done(self._raw.accept_uni())).take_stream()
        return Stream(stream) if stream else None

    async def streams(self) -> AsyncIterator[Stream]:
        """The peer's streams in both directions, until the session is over."""
        while stream := await self.accept_stream():
            yield stream

    async def uni_streams(self) -> AsyncIterator[Stream]:
        """The streams that only the peer sends on."""
        while stream := await self.accept_uni_stream():
            yield stream

    def try_send_datagram(self, data: bytes) -> bool:
        """Sends a datagram; false if it would have to wait."""
        try:
            self._raw.try_send_datagram(data)
        except _ffi.WebTransportError.WouldBlock:
            return False
        return True

    async def send_datagram(self, data: bytes) -> None:
        """Sends a datagram, waiting for room until the backpressure
        timeout."""
        if not self.try_send_datagram(data):
            (await _done(self._raw.send_datagram(data))).finish()

    async def receive_datagram(self) -> Optional[bytes]:
        """The next datagram, or ``None`` once the session is over."""
        while not self._datagrams:
            reading = await _done(self._raw.read_datagrams(_MOST_DATAGRAMS))
            some = reading.take_datagrams()
            if some is None:
                return None
            self._datagrams.extend(some)
        return self._datagrams.popleft()

    async def datagrams(self) -> AsyncIterator[bytes]:
        """The datagrams that arrive, until the session is over."""
        while (datagram := await self.receive_datagram()) is not None:
            yield datagram

    def close(self, code: int = 0, reason: str = "") -> None:
        """Ends the session, telling the peer why. Only the first close
        counts."""
        self._raw.close(code, reason)

    async def wait_closed(self) -> _ffi.Closed:
        """Waits for the end of the session, whoever closes it."""
        return (await _done(self._raw.closed())).take_closed()

    def drain(self) -> None:
        """Tells the peer the session goes away soon; it stays usable."""
        self._raw.drain()

    async def wait_draining(self) -> None:
        """Waits for the peer to say so, or for the end of the session."""
        (await _done(self._raw.draining())).finish()

    def go_away(self) -> bool:
        """Tells a client to open no more sessions on this connection."""
        return self._raw.go_away()

    def stats(self) -> _ffi.SessionStats:
        return self._raw.stats()

    def connection_stats(self) -> _ffi.ConnectionStats:
        return self._raw.connection_stats()

    async def __aenter__(self) -> Session:
        return self

    async def __aexit__(self, *_: object) -> None:
        self.close()


class Request:
    """A client's request for a session. Undecided, it is refused with 403
    when it is collected or its handshake deadline passes."""

    def __init__(self, raw: _ffi.Request) -> None:
        self._raw = raw
        self.details = raw.details()

    @property
    def path(self) -> str:
        return self.details.path

    def header(self, name: str) -> Optional[str]:
        """The first header field of this name, in any case."""
        same = (h.value for h in self.details.headers if h.name == name.lower())
        return next(same, None)

    async def accept(self) -> Session:
        return Session((await _done(self._raw.accept())).take_session())

    def reject(self, rejection: _ffi.Rejection = _ffi.Rejection.FORBIDDEN) -> None:
        self._raw.reject(rejection)


class Server:
    """A listening server. As a context manager it is closed at the end."""

    def __init__(self, raw: _ffi.Server) -> None:
        self._raw = raw

    @property
    def port(self) -> int:
        return self._raw.port()

    async def accept(self) -> Optional[Request]:
        """The next request for a session, or ``None`` once it is closed."""
        request = (await _done(self._raw.accept())).take_request()
        return Request(request) if request else None

    async def requests(self) -> AsyncIterator[Request]:
        """The requests for sessions, until the server is closed."""
        while request := await self.accept():
            yield request

    def update_tls(self, change: _ffi.TlsChange) -> None:
        """Changes the certificates of the handshakes that follow."""
        self._raw.update_tls(change)

    def mirror_datagram(
        self, sessions: Iterable[Session], data: bytes
    ) -> dict[int, _ffi.WebTransportError]:
        """Sends one datagram to many sessions without waiting. Gives the
        errors of those it did not reach, by their place."""
        return self._raw.mirror_datagram([s._raw for s in sessions], data)

    def stats(self) -> _ffi.ServerStats:
        return self._raw.stats()

    def prometheus(
        self, prefix: str = "webtransport_", labels: Optional[Mapping[str, str]] = None
    ) -> str:
        """The server's metrics as Prometheus text."""
        return self._raw.prometheus(prefix, dict(labels or {}))

    async def close(self) -> None:
        """Stops listening, closes every session and waits for them."""
        (await _done(self._raw.close())).finish()

    async def __aenter__(self) -> Server:
        return self

    async def __aexit__(self, *_: object) -> None:
        await self.close()


class Engine:
    """The threads servers and clients run on. ``connect`` and ``listen`` use
    one that all of the process shares; make one to shut it down in order or
    to choose ``server_threads``, which all its servers share: 1 to 1024, and
    2 by default."""

    def __init__(self, *, server_threads: Optional[int] = None) -> None:
        self._raw = _ffi.Engine(server_threads)

    async def connect(
        self, url: str, config: Optional[_ffi.ClientConfig] = None
    ) -> Session:
        """Connects to an ``https`` URL."""
        connecting = self._raw.connect(url, config or _ffi.ClientConfig())
        return Session((await _done(connecting)).take_session())

    async def listen(self, config: _ffi.ServerConfig) -> Server:
        """Binds a socket and starts to listen."""
        return Server((await _done(self._raw.listen(config))).take_server())

    async def logs(self) -> AsyncIterator[_ffi.LogRecord]:
        """What servers and clients with ``log`` set report."""
        while record := (await _done(self._raw.read_log())).take_log():
            yield record

    def pool_stats(self) -> _ffi.PoolStats:
        return self._raw.pool_stats()

    def export_tickets(
        self, trust: Optional[_ffi.Trust] = None, server_name: Optional[str] = None
    ) -> Optional[str]:
        """Takes the tickets for 0-RTT that connects with this ``trust``
        collected, as a token for ``import_tickets`` in this process."""
        return self._raw.export_tickets(trust or _ffi.Trust.PLATFORM(), server_name)

    def import_tickets(self, token: str, trust: Optional[_ffi.Trust] = None) -> bool:
        """Gives them back. False if the token was used before."""
        return self._raw.import_tickets(trust or _ffi.Trust.PLATFORM(), token)

    async def shutdown(self, grace: float = 5.0) -> None:
        """Closes every server and session and stops the threads."""
        (await _done(self._raw.shutdown(_ms(grace)))).finish()

    async def __aenter__(self) -> Engine:
        return self

    async def __aexit__(self, *_: object) -> None:
        await self.shutdown()


_shared: Optional[Engine] = None
_sharing = threading.Lock()


def _engine() -> Engine:
    global _shared
    with _sharing:
        if _shared is None:
            _shared = Engine()
        return _shared


async def connect(url: str, config: Optional[_ffi.ClientConfig] = None) -> Session:
    """Connects to an ``https`` URL."""
    return await _engine().connect(url, config)


async def listen(config: _ffi.ServerConfig) -> Server:
    """Binds a socket and starts to listen."""
    return await _engine().listen(config)
