# hilera

`hilera` is one queue for all heavy work on this Mac: builds, test runs, full checks and renders. One job runs at a time. The other jobs wait. Normal jobs run in the order in which they came, and low jobs run after them. A job that waited 20 minutes goes to the front.

The old name of the tool is `mac-queue`. Both commands start the same program and use the same queue. The messages start with the name that you call. "Old paths" has the paths with the old name that must continue to work.

## Use

```sh
hilera "<ticket and purpose>" <command> [arguments]
hilera --low "<job>" <command>   # goes after the normal jobs
hilera status                    # shows the active job and the waiting jobs
hilera cancel "<job>"            # stops a waiting or active job
hilera dashboard                 # opens http://127.0.0.1:4177/
```

Do not use `kill -9` to stop a job, because its command then continues to run.

## Files

- `hilera`: the program that this Mac uses. It is not in git. "Install" tells you how to build it.
- `mac-queue`: a link to `hilera`. Scripts and agents call this path, so it must continue to work.
- `mac-queue-dashboard.py`: the local server of the live page (Python 3). It stops 30 minutes after the last open page.
- `mac-queue-dashboard.html`: the live page.
- `crates/hilera`: the command-line tool in Rust.
- `crates/hilera-core`: the Rust library that the command-line tool and the later app share.
- `mac-queue.pl`: the old queue (Perl). It is only for the way back.
- `switch-queue.py`: the switch between `hilera` and the Perl tool.
- `probes/gpui-tray`: a small test app (Rust) with a GPUI window and a tray icon. The queue does not use it.

The first four files must stay in the same folder.

## Install

If `hilera` is missing, or if you want a new version, run these commands in `~/Development/hilera`, the main folder of the repository:

```sh
cargo build --release --locked
cp target/release/hilera hilera.new
mv hilera.new hilera
```

The `mv` command replaces the program in one step. Jobs that run or wait continue with the old version. A pull of the repository does not update `hilera`.

If `hilera` is missing, the command `mac-queue` fails. It does not start the Perl tool, because the Perl tool uses another queue folder.

## Way back to the Perl tool

Run this command in the main folder of the repository:

```sh
./switch-queue.py perl --wait
```

The script waits for a moment without jobs. Then it does these steps:

1. It holds the locks of both queues, so that no job starts.
2. It moves the event log and its numbered old files back to `~/Library/Logs`.
3. It makes `mac-queue` a link to `mac-queue.pl`.
4. It waits for jobs that came to the old queue at the last moment.
5. It opens the queue in `/tmp/reprise-mac-queue` and starts the dashboard again if it was open.

Run the script in a terminal without a time limit. If something stops it in the middle, run the same command again. It then finishes the switch and puts the log files together.

After this, git shows `mac-queue` as changed. Do not restore that file with git, because this also switches the tool, but without the locks. If it happened, run `./switch-queue.py hilera --wait` to repair it.

To use `hilera` again, run `./switch-queue.py hilera --wait`. While the Perl tool is in use, do not call `hilera`, because its jobs then go into the other queue.

The Perl tool must not use the folder of `hilera`. It looks only at the process number of a ticket. The folder stays after a restart, so an old ticket with the number of a new process can block the Perl tool. The Perl tool has a risk in `/tmp` too: macOS can delete its lock file after 3 days, and two jobs can then run together.

## Details

To try a change, set `MAC_QUEUE_DIR` to an empty folder and start `cargo run -- "<job>" <command>`.

To cancel a waiting or active job, give its name or the process number of its queue process to `cancel`.

The command returns when the job and its child processes ended. A process that fully detaches from the job, as a daemon does, continues to run. The same is true for a process of another user, for example a command that the job starts with `sudo`. If `sudo` is the command of the job itself, `cancel` waits until it ends. To find child processes in other process groups, the queue uses `ps`. If `ps` cannot run or gives no answer for 5 seconds, the job shows a message and these processes can continue to run. The exit code of the canceled job is usually 143, or 137 if the queue ended it by force. A command that handles the stop signal can give another exit code. If two jobs have the same name, `cancel` stops none of them and shows their process numbers. The exit code of `cancel` is 1 if it finds no job or more than one job. It does not find jobs of the Perl tool, or a command that still runs after `kill -9` of its queue process.

The queue runs the waiting jobs in this order:

1. Jobs that waited 20 minutes or more, normal and low. The job that came first runs first.
2. Other normal jobs, in the order in which they came.
3. Other low jobs, in the order in which they came.

A wait can still be longer than 20 minutes. A job never interrupts the active job, and other jobs that waited 20 minutes can be before it. The Perl version does not have the limit of 20 minutes. The dashboard does not know this limit either, so it can show the waiting jobs in a different order. `status` shows the right order.

The expected run time of a job does not change the order. A replay of 430 real jobs, with run times estimated from earlier runs, compared three orders. "Short jobs first" includes the limit of 20 minutes:

| | No limit | Limit only | Limit and short jobs first |
| --- | --- | --- | --- |
| Total wait | 24.4 h | 23.3 h | 23.2 h |
| Normal job, median wait | 149 s | 179 s | 115 s |
| Normal job, longest wait | 17 min | 23 min | 26 min |
| Low job, longest wait | 104 min | 35 min | 35 min |

With the real arrival times, the limit gives almost all of the gain in the total wait. The estimates are weak, because runs of the same script can take very different times. Short jobs first still gives normal jobs a shorter median wait, but a longer maximum.

The result for the total wait depends on the exact arrival times. The replay also ran with small random changes to them, 40 times for each size of change. Short jobs first then saved 0.1 to 0.5 h more than the limit only for changes of up to 1 minute, and 1.4 h for changes of up to 5 minutes. These are mean values.

The differences from the Perl tool also include these points:

- Before a job waits, the queue makes sure that its command exists and can run. If not, the job fails immediately with exit code 127, and the event log does not get an entry. A command that an earlier job creates must therefore exist before you add the job. The queue does not read scripts: if the interpreter in the `#!` line is missing, the job fails only after the wait.
- If a command still runs 60 seconds after a stop signal, the queue ends it by force. Child processes that still run after the command ends get 60 more seconds.
- `cancel` cannot be the name of a job, unless `--low` comes before it.
- A waiting job holds a file lock on its ticket. A ticket of a killed job cannot block the queue.
- A stop signal at the start of a job does not get lost.
- After `kill -9` of the active queue process, the next job waits until the old command and its child processes end. To find these processes, use `lsof ~/Library/"Application Support"/hilera/queue/lock`. After a normal end, a background process of the command does not block the queue. A command that closes the files it inherits, for example `sudo`, does not keep the lock.
- The exit code is 2 if the arguments are wrong, and 127 if a nested command cannot start.

The code that differs per operating system is in `crates/hilera-core/src/sys`.

## Rust checks

GitHub Actions runs these checks on macOS and Linux for each pull request and each push to `main`. To run them on your computer, use these commands in the main folder of the repository:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo build --workspace --locked
cargo test --workspace --locked --no-fail-fast
```

## Data and configuration

| Variable | Default | Content |
| --- | --- | --- |
| `MAC_QUEUE_DIR` | `~/Library/Application Support/hilera/queue` | tickets, lock and active job |
| `MAC_QUEUE_LOG` | `~/Library/Application Support/hilera/events.jsonl` | events of all jobs, for the history |
| `MAC_QUEUE_PORT` | `4177` | port of the dashboard |
| `MAC_QUEUE_NO_BROWSER` | not set | if set, the dashboard does not open the browser |

On Linux, the data folder is `~/.local/state/hilera`. If `$XDG_STATE_HOME` is set, it replaces `~/.local/state`.

If you change `MAC_QUEUE_DIR` while jobs run, two jobs can run at the same time. Each user has a separate queue. The variable `HOME` selects the queue. If a script or `sudo` changes `HOME`, its jobs use another queue.

An agent in a sandbox needs permission to write to `~/Library/Application Support/hilera`. Without it, the job fails immediately with the message "cannot write to" and the folder. The Perl tool used `/tmp`, and many sandboxes permit that folder. On 2026-12-19, all agents that used this queue ran without a sandbox.

At the end of a job, the queue moves old events if the log has a job from more than 14 days ago. This is about one time per week. A job of another user, for example with `sudo`, does not move events:

- The old log file gets a name with a number, for example `events.1.jsonl`, in the same folder. You can delete these files. To find the newest file, use the modification date and not the number, because a move can use the number of a deleted file again.
- The new log file has all jobs of the last 7 days and each job that still waits or runs. The old file has these jobs too. If you read both files, use the `id` to ignore the second copy.
- The dashboard still shows the history of the last 7 days. The usual run times come only from the jobs in the log.

To test a change without the real queue, set `MAC_QUEUE_DIR` to an empty folder. The event log then goes into that folder too.

## Old paths

Scripts and agents, for example in Reprise, call the queue by paths with the old name. Do not remove these links:

- `~/Development/mac-queue` is a link to `~/Development/hilera`, the main folder of the repository. Scripts call `~/Development/mac-queue/mac-queue`.
- `~/Development/reprise-docs/claude/tools` has links to `mac-queue` and to the two files of the dashboard.

The command `hilera` is also a link: `~/.local/bin/hilera` starts the program in `~/Development/hilera`.

The scripts `check-before-push.sh`, `sim-run.sh` and `light-tests.sh` are specific to Reprise and stay in `~/Development/reprise-docs/claude/tools`.
