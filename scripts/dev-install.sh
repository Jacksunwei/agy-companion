#!/usr/bin/env bash
set -euo pipefail
unset CDPATH

SCRIPT_DIR="$(cd -P -- "$(dirname -- "${BASH_SOURCE[0]}")" >/dev/null 2>&1 && pwd -P)"
PY_SCRIPT="${SCRIPT_DIR}/dev_install.py"

if [[ ! -f "${PY_SCRIPT}" ]]; then
  printf 'dev-install.sh: error: missing %s\n' "${PY_SCRIPT}" >&2
  exit 1
fi

PYTHON_BIN=""
for cand in python3 python; do
  if command -v "${cand}" >/dev/null 2>&1; then
    if "${cand}" -c 'import sys; sys.exit(0 if sys.version_info[0] >= 3 else 1)' >/dev/null 2>&1; then
      PYTHON_BIN="${cand}"
      break
    fi
  fi
done

if [[ -z "${PYTHON_BIN}" ]]; then
  printf 'dev-install.sh: error: Python 3 is required to run %s\n' "${PY_SCRIPT}" >&2
  exit 1
fi

exec -- "${PYTHON_BIN}" -B "${PY_SCRIPT}" ${1+"$@"}
