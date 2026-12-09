export function optionValue(name: string): string | undefined {
	const index = process.argv.indexOf(name);
	if (index === -1) return undefined;
	const value = process.argv[index + 1];
	if (!value || value.startsWith("--"))
		throw new Error(`${name} requires a value`);
	return value;
}

export function optionValues(name: string): string[] {
	const values: string[] = [];
	for (let index = 0; index < process.argv.length; index++) {
		if (process.argv[index] === name) {
			const value = process.argv[index + 1];
			if (!value || value.startsWith("--"))
				throw new Error(`${name} requires a value`);
			values.push(value);
		}
	}
	return values;
}
