#!/usr/bin/env bash
# Runs CLI invocations against the TS bundle and the Rust binary in fresh temp
# dirs and diffs stdout, stderr and exit codes (timestamps normalised).
#   TS_NODE=/path/to/node TS_BUNDLE=/path/to/dataproxy.mjs difftest/cli_compare.sh
set -u
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
NODE="${TS_NODE:-node}"
BUNDLE="${TS_BUNDLE:?set TS_BUNDLE to the bundled TS CLI}"
RUST="${RUST_BIN:-$ROOT/target/debug/dataproxy}"
KEY=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa
fail=0

normalise() {
	sed -E \
		-e 's/[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9:.]+Z/<ts>/g' \
		-e 's/\[[0-9]{2}:[0-9]{2}:[0-9]{2}\.[0-9]{3}\]/[<time>]/g' \
		-e 's#/private/tmp/#/tmp/#g'
}

# case <name> <setup-shell> <env...> -- <args...>
case_() {
	local name="$1" setup="$2"; shift 2
	local envs=()
	while [ "$1" != "--" ]; do envs+=("$1"); shift; done
	shift
	for impl in ts rs; do
		local dir; dir="$(mktemp -d /tmp/dpcmp.XXXXXX)"
		(cd "$dir" && eval "$setup")
		if [ "$impl" = ts ]; then
			(cd "$dir" && env -i PATH="$PATH" HOME="$dir" ${envs[@]+"${envs[@]}"} timeout 30 "$NODE" "$BUNDLE" "$@" >"$dir.out" 2>"$dir.err" < <(printf '%s' "${CASE_STDIN:-}"); echo "exit=$?" >>"$dir.out")
		else
			(cd "$dir" && env -i PATH="$PATH" HOME="$dir" ${envs[@]+"${envs[@]}"} timeout 30 "$RUST" "$@" >"$dir.out" 2>"$dir.err" < <(printf '%s' "${CASE_STDIN:-}"); echo "exit=$?" >>"$dir.out")
		fi
		sed "s#$dir#<dir>#g" "$dir.out" | normalise >"/tmp/dpcmp-$impl.out"
		sed "s#$dir#<dir>#g" "$dir.err" | normalise >"/tmp/dpcmp-$impl.err"
		(cd "$dir" && find . -type f ! -path './logs/*' | sort | while read -r f; do echo "== $f"; cat "$f"; echo; done) | sed "s#$dir#<dir>#g" >"/tmp/dpcmp-$impl.files"
		rm -rf "$dir" "$dir.out" "$dir.err"
	done
	if diff -u /tmp/dpcmp-ts.out /tmp/dpcmp-rs.out >/tmp/dpcmp.diff && diff -u /tmp/dpcmp-ts.err /tmp/dpcmp-rs.err >>/tmp/dpcmp.diff && diff -u /tmp/dpcmp-ts.files /tmp/dpcmp-rs.files >>/tmp/dpcmp.diff; then
		echo "ok   $name"
	else
		echo "DIFF $name"; cat /tmp/dpcmp.diff; fail=1
	fi
}

CFG="cp $ROOT/difftest/configs/basic.jsonc config.jsonc"
KEYFILE="printf '{\"network\":\"testnet\",\"privkey\":\"$KEY\"}' > data-proxy-private-key.json"

case_ help ":" -- --help
case_ no-args ":" --
case_ version ":" -- -V
case_ run-help ":" -- run --help
case_ validate-help ":" -- help validate
case_ init-help ":" -- init -h
case_ register-help ":" -- register --help
case_ enable-fast-help ":" -- enable-fast --help
case_ unknown-option ":" -- run --confg x
case_ unknown-command ":" -- foo
case_ missing-arg ":" -- register
case_ missing-value ":" -- run -c
case_ init-bad-network ":" -- init -n moon
case_ init-print-existing "touch config.json; touch k.json" -- init --print -pkf k.json
case_ init-write-config "touch k.json" -- init -pkf k.json
case_ init-write-error "touch k.json" -- init -pkf k.json -c missing/dir/config.json
case_ run-no-key ":" -- run
case_ run-bad-key-json "echo nope > data-proxy-private-key.json" -- run
case_ run-bad-key-schema "echo '{\"network\":\"foo\"}' > data-proxy-private-key.json" -- run
case_ run-bad-network ":" -- run -n moon
case_ run-missing-config "" SEDA_DATA_PROXY_PRIVATE_KEY=$KEY -- run -c x.json
case_ run-bad-json5 "printf '{bad' > c.json" SEDA_DATA_PROXY_PRIVATE_KEY=$KEY -- run -c c.json
case_ run-invalid-config "$CFG" SEDA_DATA_PROXY_PRIVATE_KEY=$KEY -- run -c config.json
case_ run-bad-log-level ":" LOG_LEVEL=verbose -- run
case_ run-bad-stdout-format ":" LOG_STDOUT_FORMAT=xml -- run
case_ run-bad-file-enabled ":" LOG_FILE_ENABLED=maybe -- run
case_ run-bad-ratio ":" OTLP_SAMPLING_RATIO=2 -- run
case_ run-invalid-private-key "$CFG" SEDA_DATA_PROXY_PRIVATE_KEY=zz PROBE_SECRET=x -- run --skip-registration-check -c config.jsonc
case_ run-no-network "$CFG" SEDA_DATA_PROXY_PRIVATE_KEY=$KEY PROBE_SECRET=x -- run -c config.jsonc
case_ run-registration-fail "$CFG" SEDA_DATA_PROXY_PRIVATE_KEY=$KEY PROBE_SECRET=x -- run -n testnet -r http://127.0.0.1:1 -c config.jsonc
case_ validate-registration-fail "$CFG" SEDA_DATA_PROXY_PRIVATE_KEY=$KEY PROBE_SECRET=x -- validate -n testnet -r http://127.0.0.1:1 -c config.jsonc
case_ run-json-stdout-error ":" LOG_STDOUT_FORMAT=json -- run -n moon
case_ validate-ok "$CFG" SEDA_DATA_PROXY_PRIVATE_KEY=$KEY PROBE_SECRET=x -- validate -c config.jsonc --skip-registration-check
case_ validate-silent "$CFG" SEDA_DATA_PROXY_PRIVATE_KEY=$KEY PROBE_SECRET=x -- validate -s -c config.jsonc --skip-registration-check
case_ validate-invalid "$CFG" SEDA_DATA_PROXY_PRIVATE_KEY=$KEY -- validate -c config.jsonc
case_ validate-env-config "$CFG" SEDA_DATA_PROXY_PRIVATE_KEY=$KEY PROBE_SECRET=x DATA_PROXY_CONFIG=config.jsonc -- validate -s --skip-registration-check
case_ register-ok "$KEYFILE" -- register seda1qypqxpq9qcrsszg2pvxq6rs0zqg3yyc5fvqx9a 1.5 --memo "hi there"
case_ register-payout "$KEYFILE" -- register seda1qypqxpq9qcrsszg2pvxq6rs0zqg3yyc5fvqx9a 0.000000000000000000001 --payout-address seda1qypqxpq9qcrsszg2pvxq6rs0zqg3yyc5fvqx9a -n devnet
case_ register-bad-address "$KEYFILE" -- register cosmos1qypqxpq9qcrsszg2pvxq6rs0zqg3yyc5lzv7xu 1
case_ register-bad-fee "$KEYFILE" -- register seda1qypqxpq9qcrsszg2pvxq6rs0zqg3yyc5fvqx9a abc
case_ register-no-network "" SEDA_DATA_PROXY_PRIVATE_KEY=$KEY -- register seda1qypqxpq9qcrsszg2pvxq6rs0zqg3yyc5fvqx9a 1
case_ register-no-key ":" -- register seda1qypqxpq9qcrsszg2pvxq6rs0zqg3yyc5fvqx9a 1 -n testnet
case_ enable-fast-missing ":" -- enable-fast abc
case_ enable-fast-print "$CFG" PROBE_SECRET=x -- enable-fast "a, b,,c" --print -c config.jsonc
SMALL="printf '{\"routes\":[{\"path\":\"/x\",\"upstreamUrl\":\"http://a\"}]}' > config.json"
case_ enable-fast-write "$SMALL" -- enable-fast "a,b"
ENABLED="printf '{\"sedaFast\":{\"enable\":true,\"allowedClients\":[]},\"routes\":[{\"path\":\"/x\",\"upstreamUrl\":\"http://a\"}]}' > config.json"
case_ enable-fast-update "$ENABLED" -- enable-fast "a"
CASE_STDIN=$'y\n' case_ enable-fast-confirm "$CFG" PROBE_SECRET=x -- enable-fast "a,b" -c config.jsonc
CASE_STDIN=$'n\n' case_ enable-fast-cancel "$CFG" PROBE_SECRET=x -- enable-fast "a,b" -c config.jsonc
case_ enable-fast-existing-only "$CFG" PROBE_SECRET=x -- enable-fast "031b84c5567b126440995d3ed5aaba0565d71e1834604819ff9c17f5e9d5dd078f" -c config.jsonc
case_ enable-fast-keep "$CFG" PROBE_SECRET=x -- enable-fast -c config.jsonc
case_ enable-fast-none "$CFG" -- enable-fast -c config.jsonc
case_ enable-fast-empty "$CFG" -- enable-fast " , " -c config.jsonc

exit $fail
