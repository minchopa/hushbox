#!/usr/bin/env bash
# Legacy spike wrapper; use scripts/measure_idle.sh <pid> [label]
exec "$(dirname "$0")/measure_idle.sh" "$@"
