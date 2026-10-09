# cleanrun
cleanrun is a small program that automatically deletes old subdirectories in some target directory.
It is meant to run on a cron job in order to remove old runs to avoid the disk filling up.

To deploy, see the repo `rit-deploy-sequencer-sync`, which also deploys this program.

## How it works
Configure by adapting the example in `examples/config.yaml`.

When invoked, cleanrun will find any subdirectory in `target` whose mtime is larger than `period`, but after `only_delete_after`, and whose directory name matches the regex defined as `delete_regex` in the config.
It will then delete it and append the subdirectory name to the `deleted_list`.
A file lock ensures this program does not run concurrently.
