#!/usr/bin/env bash
set -euo pipefail
cd -- "$(dirname -- "${BASH_SOURCE[0]}")"

channel=${FACTORY_COORDINATOR_CHANNEL:-ghcr.io/imsobluu/factory-coordinator:main}
rollback_image=factory-coordinator-rollback:local
candidate_image=factory-coordinator-candidate:local
drain=rollout/drain
pending=rollout/pending-image
rejected=rollout/rejected-image

health() {
    curl -fsS --noproxy '*' --max-time 3 http://127.0.0.1:8787/api/v1/health
}

start_image() {
    FACTORY_COORDINATOR_IMAGE="$1" docker compose up -d --no-deps --no-build --pull never coordinator
}

wait_healthy() {
    local check=$1
    for ((i = 0; i < 20; i++)); do
        if health | jq -e "$check" >/dev/null; then
            return 0
        fi
        sleep 2
    done
    return 1
}

running_image() {
    local container
    container=$(docker compose ps --all --quiet coordinator)
    [[ -n "$container" ]] && docker inspect --format '{{.Image}}' "$container"
}

rollback() {
    local expected
    expected=$(docker image inspect --format '{{.Id}}' "$rollback_image") || return 1
    echo "Restoring the previous Coordinator image" >&2
    if start_image "$rollback_image" && wait_healthy '.ok == true' &&
        [[ $(running_image) == "$expected" ]]; then
        mv -f -- "$pending" "$rejected"
        rm -f -- "$drain"
    else
        echo "Coordinator rollback failed. The rollout marker is retained for retry." >&2
        return 1
    fi
}

# Keep a journal until an image is healthy so the next invocation can recover after a host reboot.
mkdir -p rollout
exec 9>rollout/lock
flock -n 9 || exit 0
cleanup() {
    local status=$?
    if [[ -f "$pending" ]]; then
        rollback || exit 1
    fi
    rm -f -- "$drain"
    exit "$status"
}
trap cleanup EXIT
trap 'exit 1' INT TERM

if [[ -f "$pending" ]]; then
    rollback
fi
rm -f -- "$drain"

if ! old=$(running_image); then
    echo "Start the Coordinator before enabling scheduled updates." >&2
    exit 1
fi
docker pull "$channel"
candidate=$(docker image inspect --format '{{.Id}}' "$channel")
if [[ "$old" == "$candidate" ]] || [[ -f "$rejected" && $(<"$rejected") == "$candidate" ]]; then
    exit 0
fi

if ! health | jq -e '.ok == true and .drain_supported == true' >/dev/null; then
    echo "The running Coordinator must support lease draining before it can update unattended." >&2
    exit 1
fi
touch -- "$drain"
while true; do
    state=$(health)
    if jq -e '.draining == true and .drained == true' <<< "$state" >/dev/null; then
        break
    fi
    sleep 2
done

docker tag "$old" "$rollback_image"
docker tag "$candidate" "$candidate_image"
printf '%s\n' "$candidate" > "$pending"
if ! start_image "$candidate_image" ||
    ! wait_healthy '.ok == true and .draining == true and .drained == true' ||
    [[ $(running_image) != "$candidate" ]]; then
    echo "Candidate Coordinator failed its rollout health check." >&2
    exit 1
fi
rm -f -- "$pending" "$drain"
echo "Coordinator updated to $candidate"
docker image prune -f || echo "Coordinator dangling image cleanup failed." >&2
docker builder prune -f || echo "Coordinator dangling build cache cleanup failed." >&2
