"""The rest of the conformance scenarios: sizes, limits, names and endings."""

import asyncio
import unittest

from test_sessions import CERTIFICATES, LIMIT, Case, insecure, local
from webtransport_native import (
    Engine,
    Limits,
    QuicLb,
    Rejection,
    ServerConfig,
    SniCert,
    TlsChange,
    UnknownSni,
    WebTransportError,
)


class Sizes(Case):
    async def test_streams_of_every_size(self) -> None:
        async with self.pair() as (client, peer):
            for size in (0, 1, 64 << 20):
                sent = await client.open_stream()

                async def echo() -> None:
                    stream = await peer.accept_stream()
                    async for part in stream:
                        await stream.write(part)
                    await stream.finish()

                async def send() -> None:
                    await sent.write(bytes(size))
                    await sent.finish()

                async with asyncio.TaskGroup() as both:
                    both.create_task(echo())
                    both.create_task(send())
                    back = await sent.read_all(size)
                self.assertEqual(len(back), size)

    async def test_a_slow_reader_stops_the_writer(self) -> None:
        budget = 1 << 20
        limits = Limits(max_queued_bytes_per_session=budget)
        async with self.pair(local(limits=limits)) as (client, peer):
            stream = await client.open_uni_stream()
            writing = asyncio.create_task(stream.write(bytes(32 << 20)))
            received = await peer.accept_uni_stream()
            for _ in range(20):
                await asyncio.sleep(0.01)
                self.assertLessEqual(peer.stats().queued_bytes, budget)
            self.assertFalse(writing.done())
            total = 0
            while total < 32 << 20:
                total += len(await received.read(1 << 20))
            await writing


class Requests(Case):
    async def test_every_rejection(self) -> None:
        async with asyncio.timeout(LIMIT), await self.engine.listen(local()) as server:
            url = f"https://127.0.0.1:{server.port}/"
            for rejection in Rejection:
                connecting = asyncio.create_task(self.engine.connect(url, insecure()))
                (await server.accept()).reject(rejection)
                with self.assertRaises(WebTransportError):
                    await connecting
            self.assertEqual(server.stats().sessions_active, 0)


class Names(Case):
    async def test_certificates_by_name(self) -> None:
        def text(name: str) -> str:
            return (CERTIFICATES / name).read_text()

        cert, key = text("leaf.pem"), text("leaf.key")
        config = ServerConfig(
            host="127.0.0.1",
            cert_pem=cert,
            key_pem=key,
            sni_certs=[
                SniCert(server_name=name, cert_pem=cert, key_pem=key)
                for name in ("own.test", "kept.test")
            ],
            unknown_sni=UnknownSni.REJECT,
        )
        async with asyncio.timeout(LIMIT), await self.engine.listen(config) as server:

            async def known(name: str) -> bool:
                url = f"https://127.0.0.1:{server.port}/"
                connecting = asyncio.create_task(
                    self.engine.connect(url, insecure(server_name=name))
                )
                accepting = asyncio.create_task(server.accept())
                await asyncio.wait(
                    [connecting, accepting], return_when=asyncio.FIRST_COMPLETED
                )
                if not accepting.done():
                    accepting.cancel()
                    with self.assertRaises(WebTransportError):
                        await connecting
                    return False
                async with await accepting.result().accept(), await connecting:
                    return True

            self.assertTrue(await known("own.test"))
            self.assertFalse(await known("other.test"))
            server.update_tls(TlsChange(remove_names=["own.test"]))
            self.assertFalse(await known("own.test"))

    async def test_connection_ids_for_a_balancer(self) -> None:
        wrong = QuicLb(server_id=b"\x07" * 4, nonce_len=6, config_rotation=7)
        with self.assertRaises(WebTransportError.InvalidArgument):
            await self.engine.listen(local(quic_lb=wrong))
        right = QuicLb(server_id=b"\x07" * 4, nonce_len=6, config_rotation=1)
        async with self.pair(local(quic_lb=right)) as (client, peer):
            await client.send_datagram(b"x")
            self.assertEqual(await peer.receive_datagram(), b"x")


class Endings(Case):
    async def test_an_idle_session_ends(self) -> None:
        limits = Limits(idle_timeout_ms=1000, keep_alive_interval_ms=0)
        config = insecure(limits=limits)
        async with self.pair(client_config=config) as (client, _):
            closed = await client.wait_closed()
            self.assertEqual(
                (closed.code, closed.reason), (3990, "E_SESSION_IDLE_TIMEOUT")
            )

    async def test_a_server_close_ends_what_waits(self) -> None:
        async with asyncio.timeout(LIMIT):
            server = await self.engine.listen(local())
            url = f"https://127.0.0.1:{server.port}/"
            connecting = asyncio.create_task(self.engine.connect(url, insecure()))
            peer = await (await server.accept()).accept()
            client = await connecting
            waiting = [
                asyncio.create_task(wait)
                for side in (client, peer)
                for wait in (
                    side.accept_stream(),
                    side.accept_uni_stream(),
                    side.receive_datagram(),
                )
            ]
            asking = asyncio.create_task(server.accept())
            await asyncio.sleep(0)
            await server.close()
            self.assertEqual(await asyncio.gather(*waiting, asking), [None] * 7)

    async def test_engines_come_and_go(self) -> None:
        async with asyncio.timeout(60):
            for _ in range(100):
                async with Engine() as engine:
                    server = await engine.listen(local())
                    self.assertGreater(server.port, 0)

    async def test_an_engine_takes_its_number_of_server_threads(self) -> None:
        for count in (0, 1025):
            with self.assertRaises(WebTransportError.InvalidArgument):
                Engine(server_threads=count)
        await self.engine.shutdown()
        self.engine = Engine(server_threads=1)
        async with self.pair() as (client, peer):
            client.close(7, "done")
            self.assertEqual((await peer.wait_closed()).code, 7)


if __name__ == "__main__":
    unittest.main()
