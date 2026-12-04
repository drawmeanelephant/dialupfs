# Contributing to dialupfs

dialupfs is a functional filesystem first and a modem simulator second. Keep that order when changing behavior: data integrity is not negotiable, even when the connection simulation is inconvenient.

## Set up a development machine

Follow the platform instructions in [INSTALL.md](INSTALL.md). You need Rust, a FUSE implementation for mount tests, and enough patience to test a 56k filesystem.

## Make a change

1. Create a branch from `main`.
2. Make the smallest change that solves the problem.
3. Add or update tests for behavior that users can observe.
4. Run the checks:

   ```sh
   cargo fmt --all -- --check
   cargo clippy --all-targets -- -D warnings
   cargo test --all-targets
   ```

5. If filesystem behavior changed, run the real mount tests when FUSE is available:

   ```sh
   DIALUPFS_FUSE_TESTS=1 cargo test --test mount -- --ignored --test-threads=1
   ```

6. Open a pull request against `main` and fill in the test plan.

## Project expectations

- Preserve file contents. Simulated failure may interrupt an operation, but it must not corrupt or silently discard backing data.
- Keep bandwidth aggregate. Concurrent operations share one simulated link.
- Use deterministic tests. Prefer the fake clock over sleeps.
- Keep macOS and Linux behavior explicit when platforms differ.
- Treat audio as optional. Not every test machine wants a modem handshake.

## Commits and pull requests

Write commit messages that explain why the change exists. Keep pull requests focused, and include the commands you ran in the test plan. CI must pass before merge.
