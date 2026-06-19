# cleanrun
cleanrun is a small program that automatically deletes old subdirectories in some target directory.
It is meant to run on a cron job on a sequencing machine in order to remove old runs to avoid the disk filling up.

To deploy, see the repo `rit-deploy-sequencer-sync`, which also deploys this program.

## How it works
Configure by adapting the example in `examples/config.yaml`.

When invoked, clearun will find any subdirectory in `target` whose mtime is larger than `period`, but after `only_delete_after`, and whose directory name matches the Illumina NextSeq regex `^([0-9]{2}[0-2][0-9][0-3][0-9])_[A-Za-z0-9]+_[0-9]+_A[A-Za-z0-9]+$`.
It will then delete it and append the subdirectory name to the `deleted_list`.
A file lock ensures this program does not run concurrently.
