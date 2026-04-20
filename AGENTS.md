# cleanrun
This Rust CLI application scans a directory and automatically deletes all files older than a given time span. It is meant to be run on a cron job on a DNA sequencer to automatically free up disk space by removing data from old runs.

## Guidelines
After making changes, run tests with `cargo test`. If they pass, run `cargo clippy` and address warnings. Then run `cargo fmt`.
