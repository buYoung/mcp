# Common environment of the bench_* scripts. Source it with the cache folder name; it is not run on its own.
# BENCH_CLIENT picks the harness: pi (benchmark/pi), codex (benchmark/codex), or claude (benchmark/claude).
# BENCH_TARGET picks the target repo/dataset (default: grafana).
# Usage: BENCH_CLIENT=<pi|codex|claude> [BENCH_TARGET=grafana|zed] . bench_common.sh <cache name under /Volumes/Samsung_990_PRO, e.g. wsg11>
BENCH_ROOT=${BENCH_ROOT:-/Volumes/Samsung_990_PRO}
BENCH_OPS=$(cd "$(dirname "${BASH_SOURCE[0]:-$0}")" && pwd)
# The harness is the one in the checkout that holds these scripts; the harness hides that checkout from solvers.
BENCH_REPO=$(cd "$BENCH_OPS/../.." && pwd)
BENCH_LOGS=$BENCH_OPS/logs
case "${BENCH_CLIENT:-}" in
  pi|codex|claude) ;;
  *)
    echo "set BENCH_CLIENT to pi, codex, or claude" >&2
    return 1 2>/dev/null || exit 1;;
esac
BENCH_TARGET=${BENCH_TARGET:-grafana}
case "$BENCH_TARGET" in
  grafana|zed) ;;
  *)
    echo "set BENCH_TARGET to grafana or zed" >&2
    return 1 2>/dev/null || exit 1;;
esac
BENCH_PACKAGE=benchmark.$BENCH_CLIENT
BENCH_PY=${BENCH_PY:-/opt/homebrew/bin/python3}
case "${1:-}" in
  ''|*/*)
    echo "cache name is missing or is a path: '${1:-}'" >&2
    return 1 2>/dev/null || exit 1;;
esac
export BENCH_CLIENT
export BENCH_TARGET
export CODEMAP_BENCH_CACHE=$BENCH_ROOT/$1
export CODEMAP_BENCH_CLAUDE_TOKEN_FILE=${CODEMAP_BENCH_CLAUDE_TOKEN_FILE:-/Users/buyong/.config/op-secrets/claude-oauth-token}
# CodeGraph 1.6.2 refuses Node 25+; preparation uses nvm Node 24.14.0.
BENCH_NODE_BIN=${BENCH_NODE_BIN:-/Users/buyong/.nvm/versions/node/v24.14.0/bin}
export PATH=$BENCH_NODE_BIN:$PATH
mkdir -p "$BENCH_LOGS"
