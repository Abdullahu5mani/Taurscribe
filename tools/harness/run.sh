#!/bin/sh
set -eu
TASK_HARNESS_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
TASK_HARNESS_PYTHON="$TASK_HARNESS_DIR/.venv/bin/python"
if [ ! -x "$TASK_HARNESS_PYTHON" ]; then TASK_HARNESS_PYTHON=python3; fi
exec "$TASK_HARNESS_PYTHON" "$TASK_HARNESS_DIR/run.py" "$@"
