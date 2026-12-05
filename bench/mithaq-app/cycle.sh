#!/bin/sh
# export, then check (one cycle)
cd "$(dirname "$0")/../.." || exit 1
export CARGO_NET_OFFLINE=true
cargo run -q -p mithaq-cli -- check venue-desk --all 2>&1 | head -100
