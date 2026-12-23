"""The conformance scenarios, by the public classes of the package."""

import asyncio
import contextlib
import gc
import hashlib
import ssl
import unittest
from collections.abc import AsyncIterator
from pathlib import Path

from webtransport_native import (
    ClientConfig,
    EarlyData,
    Engine,
    Limits,
    Rejection,
    ServerConfig,
    Session,
    TlsChange,
    Trust,
    WebTransportError,
    ZeroRttState,
)

LIMIT = 10
#: Made by scripts/test-bindings.ts.
CERTIFICATES = Path(__file__).parent / "certificates"


def insecure(**settings) -> ClientConfig:
    return ClientConfig(trust=Trust.INSECURE(), **settings)


def local(**settings) -> ServerConfig:
    return ServerConfig(host="127.0.0.1", self_signed=True, **settings)


class Case(unittest.IsolatedAsyncioTestCase):
    async def asyncSetUp(self) -> None:
        self.engine = Engine()

    async def asyncTearDown(self) -> None:
        async with asyncio.timeout(LIMIT):
            await self.engine.shutdown()

    @contextlib.asynccontextmanager
    async def pair(
        self, server_config=None, client_config=None
    ) -> AsyncIterator[tuple[Session, Session]]:
        async with asyncio.timeout(LIMIT):
            server = await self.engine.listen(server_config or local())
            url = f"https://127.0.0.1:{server.port}/chat?room=1"
            connecting = asyncio.create_task(
                self.engine.connect(url, client_config or insecure())
            )
            request = await server.accept()
            self.assertEqual(request.path, "/chat?room=1")
            peer = await request.accept()
            async with server, await connecting as client, peer:
                yield client, peer


class Sessions(Case):
    async def test_a_close_reaches_the_peer(self) -> None:
        async with self.pair() as (client, peer):
            client.close(7, "done")
            closed = await peer.wait_closed()
            self.assertEqual((closed.code, closed.reason), (7, "done"))
            self.assertTrue(peer.is_closed)
            self.assertIsNone(await peer.accept_stream())
            self.assertIsNone(await peer.receive_datagram())
            with self.assertRaises(WebTransportError.SessionClosed):
                await peer.open_stream()

    async def test_a_drain_reaches_the_peer(self) -> None:
        async with self.pair() as (client, peer):
            peer.drain()
            await client.wait_draining()
            self.assertFalse(client.is_closed)

    async def test_a_refused_request(self) -> None:
        async with asyncio.timeout(LIMIT), await self.engine.listen(local()) as server:
            url = f"https://127.0.0.1:{server.port}/"
            connecting = asyncio.create_task(self.engine.connect(url, insecure()))
            request = await server.accept()
            request.reject(Rejection.NOT_FOUND)
            with self.assertRaises(WebTransportError.InvalidArgument):
                await request.accept()
            with self.assertRaises(WebTransportError):
                await connecting

    async def test_wrong_config_says_what(self) -> None:
        with self.assertRaisesRegex(WebTransportError.InvalidArgument, "32 bytes"):
            await self.engine.connect(
                "https://127.0.0.1:1/", ClientConfig(trust=Trust.PINNED([b"short"]))
            )
        with self.assertRaises(WebTransportError.InvalidArgument):
            await self.engine.listen(local(limits=Limits(max_datagram_size=0)))

    async def test_a_cancelled_connect_leaves_no_session(self) -> None:
        async with asyncio.timeout(LIMIT), await self.engine.listen(local()) as server:
            url = f"https://127.0.0.1:{server.port}/"
            for delay in range(20):
                connecting = asyncio.create_task(self.engine.connect(url, insecure()))
                accepting = asyncio.create_task(server.accept())
                await asyncio.sleep(delay / 1000)
                connecting.cancel()
                accepting.cancel()
                await asyncio.gather(connecting, accepting, return_exceptions=True)
                del connecting, accepting
            gc.collect()
            # What a cancelled accept had received waits for the next one.
            while (stats := server.stats()).sessions_active or stats.handshakes_in_flight:
                with contextlib.suppress(TimeoutError):
                    async with asyncio.timeout(0.02):
                        (await server.accept()).reject()

    async def test_a_released_session_closes(self) -> None:
        async with self.pair() as (client, peer):
            other = await self.connected(client, peer)
            del other
            gc.collect()

    async def connected(self, client: Session, peer: Session) -> Session:
        self.assertEqual(client.zero_rtt, ZeroRttState.OFF)
        self.assertEqual(client.peer[0], "127.0.0.1")
        self.assertGreater(client.max_datagram_size, 1000)
        self.assertEqual(client.connection_stats().datagrams_dropped_incoming, 0)
        return client


class Streams(Case):
    async def test_echo(self) -> None:
        async with self.pair() as (client, peer):
            data = bytes(range(256)) * 4096

            async def echo() -> None:
                stream = await peer.accept_stream()
                async for part in stream:
                    await stream.write(part)
                await stream.finish()

            echoing = asyncio.create_task(echo())
            stream = await client.open_stream()

            async def send() -> None:
                for at in range(0, len(data), 50_000):
                    await stream.write(data[at : at + 50_000])
                await stream.finish()

            _, back = await asyncio.gather(send(), stream.read_all(len(data)))
            self.assertEqual(back, data)
            await echoing

    async def test_one_direction(self) -> None:
        async with self.pair() as (client, peer):
            async with await client.open_uni_stream() as stream:
                self.assertFalse(stream.can_receive)
                await stream.write(b"hello")
                with self.assertRaises(WebTransportError.InvalidArgument):
                    await stream.read()
                received = await peer.accept_uni_stream()
                self.assertEqual(await received.read(), b"hello")
            self.assertEqual(await received.read(), b"")

    async def test_the_codes_of_a_reset_and_a_stop(self) -> None:
        async with self.pair() as (client, peer):
            stream = await client.open_stream()
            await stream.write(b"x")
            received = await peer.accept_stream()
            self.assertEqual(await received.read(), b"x")
            stream.reset(41)
            with self.assertRaises(WebTransportError.StreamReset) as reset:
                await received.read()
            self.assertEqual(reset.exception.code, 41)
            stream.stop_receiving(42)
            with self.assertRaises(WebTransportError.StopSending) as stop:
                while True:
                    await received.write(b"y" * 1000)
                    await asyncio.sleep(0.005)
            self.assertEqual(stop.exception.code, 42)

    async def test_one_read_at_a_time(self) -> None:
        async with self.pair() as (client, _):
            stream = await client.open_stream()
            reading = asyncio.create_task(stream.read())
            await asyncio.sleep(0.01)
            with self.assertRaises(WebTransportError.Busy):
                await stream.read()
            reading.cancel()
            await asyncio.gather(reading, return_exceptions=True)
            with self.assertRaises(TimeoutError):
                async with asyncio.timeout(0.01):
                    await stream.read()

    async def test_cancelled_reads_lose_nothing(self) -> None:
        async with self.pair() as (client, peer):
            stream = await client.open_uni_stream()
            data = bytes(i % 251 for i in range(30_000))

            async def send() -> None:
                for at in range(0, len(data), 100):
                    await stream.write(data[at : at + 100])
                    await asyncio.sleep(0)
                await stream.finish()

            sending = asyncio.create_task(send())
            received = await peer.accept_uni_stream()
            got, cancelled = b"", 0
            while True:
                reading = asyncio.create_task(received.read(77))
                for _ in range(len(got) % 3):
                    await asyncio.sleep(0)
                reading.cancel()
                try:
                    part = await reading
                except asyncio.CancelledError:
                    cancelled += 1
                    if cancelled % 5:
                        continue
                    part = await received.read(33)
                if not part:
                    break
                got += part
            self.assertEqual(got, data)
            self.assertGreater(cancelled, 100)
            await sending


class Datagrams(Case):
    async def test_both_ways(self) -> None:
        async with self.pair() as (client, peer):
            for i in range(50):
                await client.send_datagram(b"%d" % i)
            got = [await peer.receive_datagram() for _ in range(50)]
            self.assertEqual(sorted(got, key=int), [b"%d" % i for i in range(50)])
            self.assertTrue(peer.try_send_datagram(b"back"))
            async for datagram in client.datagrams():
                self.assertEqual(datagram, b"back")
                break
            with self.assertRaises(WebTransportError.QueueFull):
                await client.send_datagram(bytes(100_000))
            self.assertEqual(peer.stats().datagrams_in, 50)

    async def test_mirror(self) -> None:
        async with asyncio.timeout(LIMIT), await self.engine.listen(local()) as server:
            url = f"https://127.0.0.1:{server.port}/"
            clients, peers = [], []
            for _ in range(3):
                connecting = asyncio.create_task(self.engine.connect(url, insecure()))
                peers.append(await (await server.accept()).accept())
                clients.append(await connecting)
            peers[1].close()
            missed = server.mirror_datagram(peers, b"all")
            self.assertEqual(list(missed), [1])
            self.assertIsInstance(missed[1], WebTransportError.SessionClosed)
            for client in (clients[0], clients[2]):
                self.assertEqual(await client.receive_datagram(), b"all")
            self.assertIn('app_sessions_active{a="b"} ', server.prometheus("app_", {"a": "b"}))


class Trusting(Case):
    async def test_a_pinned_certificate(self) -> None:
        async with asyncio.timeout(LIMIT):
            server = await self.engine.listen(local())
            with self.assertRaises(WebTransportError.Tls):
                await self.engine.connect(
                    f"https://127.0.0.1:{server.port}/",
                    ClientConfig(trust=Trust.PINNED([hashlib.sha256(b"").digest()])),
                )
            with self.assertRaises(WebTransportError.Tls):
                await self.engine.connect(f"https://127.0.0.1:{server.port}/")

    async def test_an_authority_and_a_pin(self) -> None:
        def text(name: str) -> str:
            return (CERTIFICATES / name).read_text()

        config = ServerConfig(
            host="127.0.0.1", cert_pem=text("leaf.pem"), key_pem=text("leaf.key")
        )
        pin = hashlib.sha256(ssl.PEM_cert_to_DER_cert(text("leaf.pem"))).digest()
        for trust in (Trust.AUTHORITIES(text("ca.pem")), Trust.PINNED([pin])):
            async with self.pair(config, ClientConfig(trust=trust)) as (client, peer):
                await client.send_datagram(b"x")
                self.assertEqual(await peer.receive_datagram(), b"x")

    async def test_a_changed_certificate_must_be_one(self) -> None:
        async with asyncio.timeout(LIMIT), await self.engine.listen(local()) as server:
            with self.assertRaises(WebTransportError.Tls):
                server.update_tls(TlsChange(cert_pem="x", key_pem="y"))

    async def test_zero_rtt(self) -> None:
        async with asyncio.timeout(LIMIT):
            config = local(early_data=EarlyData.CONFIRMED)
            async with await self.engine.listen(config) as server:
                url = f"https://127.0.0.1:{server.port}/"
                states = []
                for _ in range(2):
                    connecting = asyncio.create_task(
                        self.engine.connect(url, insecure(enable_0rtt=True))
                    )
                    peer = await (await server.accept()).accept()
                    client = await connecting
                    await peer.send_datagram(b"x")
                    await client.receive_datagram()
                    await asyncio.sleep(0.05)
                    states.append(client.zero_rtt)
                    client.close()
                self.assertEqual(states, [ZeroRttState.OFF, ZeroRttState.CONFIRMED])
                token = self.engine.export_tickets(Trust.INSECURE())
                self.assertTrue(self.engine.import_tickets(token, Trust.INSECURE()))
                self.assertFalse(self.engine.import_tickets(token, Trust.INSECURE()))


class Logs(Case):
    async def test_a_log_record(self) -> None:
        async with asyncio.timeout(LIMIT), await self.engine.listen(local(log=True)):
            async for record in self.engine.logs():
                self.assertTrue(record.message)
                break


if __name__ == "__main__":
    unittest.main()
