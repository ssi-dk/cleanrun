# cleanrun
cleanrun is a small program that automatically deletes old subdirectories in some target directory.
It is meant to run on a cron job on a sequencing machine in order to remove old runs.

This crate is SSI internal.

## Usage
### On Computerome
1. Install Rust via `rustup`: https://rustup.rs/
2. Compile with `cargo build --release --target x86_64-unknown-linux-musl`
3. Move the compiled binary to calc's `/srv/data/NGS_Kaare/rit_managed/scripts/cleanrun` - overwrite existing binary
4. Copy the `deploy` directory to calc's `/srv/data/NGS_Kaare/rit_managed/scripts/rit-deploy-cleanrun`

### On sequencing machine
5. Download `/srv/data/NGS_Kaare/rit_managed` to the machine
6. Test it works by running `<CLEANRUN> --config-path <CONFIG> --dry-run`. Use the absolute path to the `cleanrun` binary and the absolute path to the config file in `rit-deploy-cleanrun` that matches the sequencer
7. If it worked, add a new cron job to `~/crontab.d`: `0 0 * * * <CLEANRUN> --config-path <CONFIG>` with the same values for cleanrun and config as you used in the test command above. This makes the program run daily at midnight
8. Schedule cronjobs with `cat ~/crontab.d/*.cron | crontab -`
