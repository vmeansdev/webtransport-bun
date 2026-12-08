export type Violation = { file: string; line: number; message: string };
export type ReleaseToolchain = {
	schemaVersion: 1;
	bun: string[];
	rust: string[];
	node: string[];
	deno: string[];
	python: string[];
	npm: string[];
	wasmBindgen: string[];
	cargoAudit: string[];
	cargoFuzz: string[];
	cargoLlvmCov: string[];
	napiRsCli: string[];
	playwright: string[];
	wbn: string[];
	wbnSign: string[];
};
