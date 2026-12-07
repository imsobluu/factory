#!/usr/bin/env bash
set -euo pipefail
cd -- "$(dirname -- "${BASH_SOURCE[0]}")"
fixture=$(mktemp -d "$PWD/.rollout-fixture.XXXXXXXX")
trap 'rm -rf -- "$fixture"' EXIT
cp ../update-coordinator.sh "$fixture/"
cd -- "$fixture"
mkdir bin data
printf 'fixture WAL' > data/state.db-wal
export PATH="$PWD/bin:$PATH"

cat > bin/docker <<'MOCK'
#!/bin/bash
set -eu
case "$1 $2" in
    'compose ps') echo coordinator ;;
    'compose up')
        echo "start $FACTORY_COORDINATOR_IMAGE" >> calls
        case "$FACTORY_COORDINATOR_IMAGE" in
            *candidate*) test -f rollout/drain; cat candidate > running ;;
            *rollback*) cat rollback > running ;;
            *) exit 1 ;;
        esac
        ;;
    'inspect --format') cat running ;;
    'pull '*) echo pull >> calls ;;
    'image inspect')
        case "$5" in
            *rollback*) cat rollback ;;
            *) cat available ;;
        esac
        ;;
    'image prune'|'builder prune')
        test "$#" -eq 3 && test "$3" = -f || exit 1
        test ! -e rollout/drain && test ! -e rollout/pending-image || exit 1
        test "$(<running)" = "$(<candidate)" && test -s rollback || exit 1
        echo "$1 prune" >> calls
        test ! -e prune-fails
        ;;
    'tag '*)
        case "$3" in
            *candidate*) echo "$2" > candidate ;;
            *rollback*) echo "$2" > rollback ;;
            *) exit 1 ;;
        esac
        ;;
    *) exit 1 ;;
esac
MOCK

cat > bin/curl <<'MOCK'
#!/bin/bash
set -eu
if [[ $(<running) == bad ]]; then
    exit 22
fi
if [[ -f rollout/drain ]]; then
    if [[ ! -f observed-active ]]; then
        : > observed-active
        echo active >> calls
        echo '{"ok":true,"drain_supported":true,"draining":true,"drained":false}'
    else
        echo drained >> calls
        echo '{"ok":true,"drain_supported":true,"draining":true,"drained":true}'
    fi
else
    echo '{"ok":true,"drain_supported":true,"draining":false,"drained":false}'
fi
MOCK

printf '#!/bin/sh\nexit 0\n' > bin/flock
printf '#!/bin/sh\nexit 0\n' > bin/sleep
chmod +x bin/*

printf 'old\n' > running
printf 'new\n' > available
./update-coordinator.sh
[[ $(<running) == new && ! -e rollout/drain && ! -e rollout/pending-image ]]
[[ $(head -n 4 calls) == $'pull\nactive\ndrained\nstart factory-coordinator-candidate:local' ]]
[[ $(tail -n 2 calls) == $'image prune\nbuilder prune' && $(<rollback) == old ]]

printf 'bad\n' > available
if ./update-coordinator.sh; then exit 1; fi
[[ $(<running) == new && $(<rollout/rejected-image) == bad && ! -e rollout/drain ]]
grep -qx 'start factory-coordinator-rollback:local' calls
[[ $(grep -c ' prune$' calls) == 2 ]]
./update-coordinator.sh
[[ $(tail -n 1 calls) == pull ]]

# Restart with a journal left by an interrupted deployment.
printf 'bad\n' > running
printf 'bad\n' > rollout/pending-image
touch rollout/drain
./update-coordinator.sh
[[ $(<running) == new && ! -e rollout/pending-image && ! -e rollout/drain ]]

# Cleanup errors must leave a healthy rollout committed, with its rollback tag available.
touch prune-fails
printf 'next\n' > available
./update-coordinator.sh
[[ $(<running) == next && $(<rollback) == new && ! -e rollout/pending-image && ! -e rollout/drain ]]
[[ $(grep -c ' prune$' calls) == 4 ]]
[[ $(<data/state.db-wal) == 'fixture WAL' ]]
echo "Coordinator rollout fixtures passed"
