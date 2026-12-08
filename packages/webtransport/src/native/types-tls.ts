/** TLS configuration for server (cert/key) or client (CA, SNI). */
export type ServerTlsSniEntry = {
	serverName: string;
	certPem: string | Uint8Array;
	keyPem: string | Uint8Array;
};

export type UnknownSniPolicy = "reject" | "default";

export type ServerTlsSnapshot = {
	sniServerNames: string[];
	unknownSniPolicy: UnknownSniPolicy;
};

/**
 * A partial server TLS update for `server.updateTls()`. Every field is
 * optional and an omitted field keeps its current value; the same shape and
 * semantics apply on the native and wasm servers. The update is validated as a
 * whole and applied atomically: a refused update changes nothing.
 */
export type ServerTlsUpdate = {
	/** New default certificate. Must be given together with `keyPem`. */
	certPem?: string | Uint8Array;
	/** New default private key. Must be given together with `certPem`. */
	keyPem?: string | Uint8Array;
	/** Replaces the whole SNI map; `[]` clears it. Applied before `sniRemove` and `sniUpsert`. */
	sni?: ServerTlsSniEntry[];
	/** Inserts or replaces individual SNI entries, leaving the rest of the map. */
	sniUpsert?: ServerTlsSniEntry[];
	/**
	 * Removes individual SNI entries by name (case-insensitive). Each name must
	 * exist in the map as it stands after any `sni` replacement, else the whole
	 * update is refused with `E_INVALID_ARGUMENT`.
	 */
	sniRemove?: string[];
	/** Unknown SNI handling. */
	unknownSniPolicy?: UnknownSniPolicy;
};

export type TlsOptions = {
	/** PEM-encoded certificate (server) or CA (client). */
	certPem: string | Uint8Array;
	/**
	 * PEM-encoded private key (server only). Unencrypted PKCS#8
	 * (`BEGIN PRIVATE KEY`), SEC1 ECDSA (`BEGIN EC PRIVATE KEY`), and PKCS#1 RSA
	 * (`BEGIN RSA PRIVATE KEY`) are accepted; encrypted keys are not.
	 */
	keyPem: string | Uint8Array;
	/**
	 * Client only: extra CA certificates (PEM) to trust when verifying the
	 * server. `createServer` rejects it with `E_UNSUPPORTED_ARGUMENT` (no
	 * client-certificate verification on the server).
	 */
	caPem?: string | Uint8Array;
	/** SNI for client mode; for server, used in logs/metrics. */
	serverName?: string;
	/** Optional additional SNI certificates for server mode. */
	sni?: ServerTlsSniEntry[];
	/** Unknown SNI handling for server mode. Default "reject". No-SNI still uses default cert. */
	unknownSniPolicy?: UnknownSniPolicy;
	/** When true, allow empty cert/key fallback in production (dev only). */
	allowSelfSigned?: boolean;
};
