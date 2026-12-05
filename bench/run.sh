#!/usr/bin/env bash
# SPDX-License-Identifier: MIT
# Copyright (c) 2026 Ahmed Salah (bnnazer)
#
# Runs the venue desk benchmark: the hand-written SQL reference (three modes) against its Mithaq
# port (four strategies), on a private durable Postgres (fsync on) that is created under
# target/bench-pgdata and deleted afterwards. Needs initdb, pg_ctl and psql on PATH.
#
#   bench/run.sh                         scenario cloud: 64 workers, a 5 ms round trip to the database
#   bench/run.sh --scenario flash-sale   64 buyers 1 ms away rushing 4 rooms and 2 promo coupons
#   bench/run.sh --modes ref-for-update,mithaq-planned --workers 32 --seconds 30
#   bench/run.sh --rtt-us 500            a scenario with another round trip (0: same host)
#   DATABASE_URL=postgres://... bench/run.sh    use your own server (its venue desk tables are DROPPED)
set -euo pipefail
cd "$(dirname "$0")/.."
exec cargo run --release -q -p mithaq-bench -- "$@"
