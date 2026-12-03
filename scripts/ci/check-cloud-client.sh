#!/usr/bin/env bash
set -euo pipefail

cd "$(git rev-parse --show-toplevel)/cloud"
scratch="$(git rev-parse --absolute-git-dir)/scratch"
mkdir -p "$scratch"
state="$(mktemp -d "$scratch/cloud-client.XXXXXXXX")"
worker=
cleanup() {
  if [[ -n "$worker" ]]; then
    kill "$worker" 2>/dev/null || true
    wait "$worker" 2>/dev/null || true
  fi
  rm -rf -- "$state"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

port="${KIELBOX_CLOUD_TEST_PORT:-18787}"
export KIELBOX_CLOUD_TEST_URL="http://localhost:$port"
export KIELBOX_CLOUD_STATE="$state" CLOUDFLARE_ENV=dev
TMPDIR="$state" cargo test --locked --manifest-path ../Cargo.toml -p cloud
node_modules/.bin/wrangler d1 migrations apply DB --local --env dev --persist-to "$state"
node_modules/.bin/vite dev --host 127.0.0.1 --port "$port" --strictPort >"$state/worker.log" 2>&1 &
worker=$!

for ((attempt = 0; attempt < 60; attempt++)); do
  if ! kill -0 "$worker" 2>/dev/null; then break; fi
  if curl --silent --fail --noproxy '*' --max-time 1 -H 'X-Dev-Identity: e2e@example.com' \
      "$KIELBOX_CLOUD_TEST_URL/api/me" >/dev/null; then
    cd ..
    test_name=seventy_mib_multipart_upload_reads_back_by_range
    if TMPDIR="$state" cargo test --locked -p cloud --test e2e "$test_name" \
      -- --ignored --exact --nocapture | tee "$state/client.log" &&
      grep -Fxq "test $test_name ... ok" "$state/client.log"; then
      exit 0
    fi
    break
  fi
  sleep 1
done
cat "$state/worker.log" >&2
exit 1
