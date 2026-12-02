#!/bin/sh
set -eu
PROJECT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$PROJECT"
printf '%s  %s\n' '10b8f3d5515f334bd4531485b4f2397a352313f54cc750a8194597918d7d2467' 'bin/silverc' | sha256sum --check -
