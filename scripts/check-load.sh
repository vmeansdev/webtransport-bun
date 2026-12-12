#!/usr/bin/env bash
# Refuse to start timing-sensitive work on an overloaded machine: a loop
# reproducer or a soak measured at a load of several times the core count
# reports the load, not the code. Limit: CHECK_LOAD_FACTOR x cores (default 2).
set -euo pipefail

if [[ -r /proc/loadavg ]]; then
	load=$(cut -d' ' -f1 /proc/loadavg)
	cores=$(nproc)
else
	load=$(sysctl -n vm.loadavg | awk '{print $2}')
	cores=$(sysctl -n hw.ncpu)
fi
factor=${CHECK_LOAD_FACTOR:-2}

if awk -v l="$load" -v c="$cores" -v f="$factor" 'BEGIN { exit !(l > f * c) }'; then
	echo "check-load: 1-minute load $load exceeds $factor x $cores cores; find what is running before measuring:" >&2
	ps -axo pid,ppid,pcpu,etime,comm -r 2>/dev/null | head -6 >&2 || true
	exit 1
fi
echo "check-load: load $load on $cores cores"
