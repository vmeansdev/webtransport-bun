/** One hostname-specific certificate of the server's SNI map. */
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

/** TLS configuration of {@link createServer} (`ServerOptions.tls`). */
export type ServerTlsOptions = {
	/** PEM-encoded certificate chain. */
	certPem: string | Uint8Array;
	/**
	 * PEM-encoded private key. Unencrypted PKCS#8 (`BEGIN PRIVATE KEY`), SEC1
	 * ECDSA (`BEGIN EC PRIVATE KEY`), and PKCS#1 RSA (`BEGIN RSA PRIVATE KEY`)
	 * are accepted; encrypted keys are not.
	 */
	keyPem: string | Uint8Array;
	/** Optional additional SNI certificates. */
	sni?: ServerTlsSniEntry[];
	/** Unknown SNI handling. Default "reject". No-SNI still uses default cert. */
	unknownSniPolicy?: UnknownSniPolicy;
	/** When true, allow empty cert/key fallback in production (dev only). */
	allowSelfSigned?: boolean;
};

/**
 * The TLS options type `createServer` took before {@link ServerTlsOptions}
 * existed, kept so code that imports it still compiles. Its two extra fields
 * are refused by the server: `createServer` and `updateTls()` throw
 * `E_UNSUPPORTED_ARGUMENT` for `caPem` (no client-certificate verification)
 * and for `serverName` (a server picks certificates by SNI through `sni`).
 * The client's options are `ClientOptions.tls`.
 *
 * @deprecated Use {@link ServerTlsOptions} for `createServer`.
 */
export type TlsOptions = ServerTlsOptions & {
	/** Refused by the server with `E_UNSUPPORTED_ARGUMENT`. */
	caPem?: string | Uint8Array;
	/** Refused by the server with `E_UNSUPPORTED_ARGUMENT`. */
	serverName?: string;
};
