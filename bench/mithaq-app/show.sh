#!/bin/sh
# show.sh <deed name or index>: one deed of the whole design, written out with its derived locks
cd "$(dirname "$0")/../.." || exit 1
cargo run -q -p mithaq-cli -- inspect target/miq/venue-desk --deed "$1"
