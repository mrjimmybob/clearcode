#!/bin/sh
# Runs every test, including the destructive ones, in a throwaway Linux container.
#
# The source is mounted read-only and nothing else from the host is visible. Build caches live in
# named volumes that belong to the container engine. Set ENGINE=docker to use Docker.
set -eu

engine=${ENGINE:-podman}
image=${IMAGE:-docker.io/library/rust:1}
source=${1:-$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)}
[ -n "$source" ] || { echo "error: cannot determine the source directory" >&2; exit 1; }

# Two anonymous volumes on one filesystem stand in for a bind mount inside a project.
exec "$engine" run --rm \
    --mount "type=bind,source=$source,target=/source,readonly" \
    --volume clearcode-test-target:/work/target \
    --volume clearcode-test-cargo:/cargo \
    --volume /mounts \
    --volume /mounts/projects/app/node_modules \
    "$image" sh -euc '
        [ -e /run/.containerenv ] || [ -e /.dockerenv ] || { echo "not a container" >&2; exit 1; }
        useradd --create-home tester
        mkdir -p /fixtures
        cp -r /source/Cargo.toml /source/Cargo.lock /source/src /source/tests /work/
        echo "{}" > /mounts/projects/app/package.json
        echo x > /mounts/projects/app/node_modules/x
        chown -R tester /fixtures /mounts
        chown tester /work /work/target /cargo
        rustup component add clippy rustfmt >/dev/null 2>&1
        # Rclone checks that exclusion lists match exactly what they should.
        apt-get update -qq >/dev/null
        DEBIAN_FRONTEND=noninteractive apt-get install -y -qq rclone >/dev/null
        rclone version | head -n 1
        # An ordinary user, so that permission checks behave as they do for real users.
        exec su tester -c "
            set -eu
            export PATH=$PATH CARGO_HOME=/cargo
            export CLEARCODE_FIXTURES=/fixtures CLEARCODE_TEST_MOUNT=/mounts/projects
            export CLEARCODE_REQUIRE_RCLONE=1
            cd /work
            cargo clippy --quiet --all-targets -- -D warnings
            cargo test --quiet --no-fail-fast
            cargo test --quiet --test destructive -- --ignored
        "
    '
