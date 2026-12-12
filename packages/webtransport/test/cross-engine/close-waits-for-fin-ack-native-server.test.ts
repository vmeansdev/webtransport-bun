/**
 * A W3C `writer.close()` resolves once the peer acknowledged every byte and
 * the FIN, on every client × `/portable` server pair, for streams the client
 * and the server opened, bidi and uni (docs/PARITY_MATRIX.md). The ACK needs
 * only the peer's transport to receive the bytes: a write already waited for
 * the peer's flow-control credit, so a peer that reads nothing still acks.
 * Until 1.0.0 a wasm close() resolved as soon as the FIN was queued, so
 * `await writer.close(); session.close()` lost the bytes still in flight.
 * Every other ending settles close() as native does: the peer's STOP_SENDING
 * rejects with E_STOP_SENDING and its code, a session that ends first with
 * E_SESSION_CLOSED.
 *
 * This file runs every client engine against a native `/portable` server;
 * close-waits-for-fin-ack-wasm-server.test.ts runs the wasm server.
 */
import { describeCloseWaitsForFinAck } from "../helpers/fin-ack-suite.js";

describeCloseWaitsForFinAck("native");
