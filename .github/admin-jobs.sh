#!/usr/bin/env bash
# Which admin jobs of ci.yml can the change from commit $1 to commit $2 break? Prints
# `<job>=true` or `<job>=false` for each. Any failure ends without an answer, and ci.yml
# then runs the job.
set -euo pipefail

changed=$(git diff --name-only --no-renames "$1" "$2")
touches() { grep -qE "^($1)/" <<< "$changed" && echo true || echo false; }

echo "admin=$(touches 'web|\.github')"

# The unit tests also read files of the server, such as the import plans that its own tests
# use: three folders up from web/admin/tests is the root. The paths come from the tests, so a test that reads a new place needs no change here.
outside=$(grep -rhoE '(\.\./){3,}[A-Za-z0-9_-]+(/[A-Za-z0-9_-]+)?' web/admin/tests |
  sed -E 's#^(\.\./)+##' | sort -u | paste -sd'|')
echo "admin-tests=$(touches "web|\.github|$outside")"
