#!/bin/sh
set -eu
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
export GOOSE_CLEAR402_DISCOVERY=1 GOOSE_CLEAR402_SPEND=1
export GOOSE_CLEAR402_CONTEXT_POLICY=standard GOOSE_CLEAR402_MAX_CHARGE=1024
export GOOSE_MAX_TOKENS=2048 GOOSE_MODE=approve
export GOOSE_SYSTEM_PROMPT_FILE_PATH="$dir/clear402-local.txt"
exec "${GOOSE_BIN:-goose}" run --interactive --recipe "$dir/clear402-local.yaml" \
  --provider clear402 --model qwen3:8b
