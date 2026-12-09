#!/bin/sh
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
bin=${REN_BIN:-$HOME/.cargo/bin}
base=${1:?usage: showcase.sh <empty-directory>}
mkdir -p "$base/work"
export REN_DATA_DIR="$base/data"
cd "$base/work"
printf 'storage: PostgreSQL\n' > storage.txt
printf 'authentication: tokens\n' > authentication.txt
printf 'networking: tcp\n' > networking.txt
"$bin/ren" settings --script "$root/fixtures/mock/showcase.json" --no-verify >/dev/null
for agent in sora mori nami; do
    "$bin/ren" new "$agent" "Document the $agent area" >/dev/null
done
"$bin/ren" permissions main delegate allow >/dev/null
echo "REN_DATA_DIR=$REN_DATA_DIR  workspace=$base/work"
