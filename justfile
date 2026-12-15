# just cheatsheet https://cheatography.com/linux-china/cheat-sheets/justfile/

# `just jobs=N <recipe>` caps build and test parallelism for that run; unset leaves CARGO_BUILD_JOBS and
# NEXTEST_TEST_THREADS as inherited, or as cargo's own default when not set.
jobs := ""
export CARGO_BUILD_JOBS := if jobs != "" { jobs } else { env_var_or_default('CARGO_BUILD_JOBS', num_cpus()) }
export NEXTEST_TEST_THREADS := if jobs != "" { jobs } else { env_var_or_default('NEXTEST_TEST_THREADS', 'num-cpus') }

# List all available targets
default:
    @just --list

# Run the test suite, all features so sim- and elf-gated tests run too
test:
    cargo nextest run --no-fail-fast --all-features

# Format and lint checks (what CI runs)
lint:
    cargo fmt --check
    cargo clippy --all-targets --all-features -- -D warnings
    spl check

# picoboot_host is a library crate, no binary to install on this PC
install:
    cargo build --release

# Library crate, nothing runs on this PC: pull current main and check it still builds
deploy:
    test -z "$(git status --porcelain)" || (echo "local changes present, refusing to deploy" >&2 && exit 1)
    git pull --ff-only
    just install
