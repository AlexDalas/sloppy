#!/bin/sh
# Compare our tags with Picard's: scripts/picard-diff.sh <our album folder> <Picard's copy>
# (Same as `sloppy-cli picard-diff`; see docs/milestones/M2.md for the Picard steps.)
set -eu
cd "$(dirname "$0")/.."
exec cargo run -q -p sloppy-core --bin sloppy-cli -- picard-diff "$@"
