"""WebTransport over HTTP/3, for servers and clients, on asyncio.

    async with await connect("https://example.com/chat") as session:
        async with await session.open_stream() as stream:
            await stream.write(b"hello")
"""

from ._aio import Engine, Request, Server, Session, Stream, connect, listen
from ._ffi import (
    ClientConfig,
    Closed,
    CongestionControl,
    ConnectionStats,
    EarlyData,
    Header,
    Limits,
    LogRecord,
    LogSeverity,
    PoolStats,
    QuicLb,
    RateLimits,
    Rejection,
    RequestDetails,
    ServerConfig,
    ServerStats,
    SessionStats,
    SniCert,
    Steering,
    TlsChange,
    Trust,
    UnknownSni,
    WebTransportError,
    ZeroRttState,
)

__all__ = [
    "ClientConfig",
    "Closed",
    "CongestionControl",
    "ConnectionStats",
    "EarlyData",
    "Engine",
    "Header",
    "Limits",
    "LogRecord",
    "LogSeverity",
    "PoolStats",
    "QuicLb",
    "RateLimits",
    "Rejection",
    "Request",
    "RequestDetails",
    "Server",
    "ServerConfig",
    "ServerStats",
    "Session",
    "SessionStats",
    "SniCert",
    "Steering",
    "Stream",
    "TlsChange",
    "Trust",
    "UnknownSni",
    "WebTransportError",
    "ZeroRttState",
    "connect",
    "listen",
]
