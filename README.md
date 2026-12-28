# hilera

`hilera` is one queue for all heavy work on this Mac: builds, test runs, full checks and renders. Usually one job runs, and a second job can run beside it if the computer has room. The other jobs wait. Normal jobs run in the order in which they came, and low jobs run after them. A job that waited 20 minutes goes to the front.

## Install

You need a Mac with Apple silicon and macOS 15 or newer. On an older version, macOS does not open the app and tells you which version it needs.

1. Download [Hilera-macos-arm64.dmg](https://github.com/fslzrr/hilera/releases/latest/download/Hilera-macos-arm64.dmg) and open it.
2. Double-click Hilera. If macOS asks, click "Open".

Hilera installs itself in the Applications folder, adds the command `hilera` to the terminal and opens its window. It needs no password. Then open a new terminal and start a first job:

```sh
hilera "my first job" sleep 10
```

The window shows the job.

The app does these things at its start:

- If no Hilera is installed, the app in the DMG file copies itself to `/Applications`, or to `~/Applications` if you cannot change that folder. Then it opens the copy.
- It makes the link `~/.local/bin/hilera`, which leads to the program in the app. A new version of the app is therefore also the new version of the command. If another program has this name, the app does not change it and shows a message.
- It adds one line to `~/.zshenv`, or to the profile file of Bash. For fish, it makes the file `~/.config/fish/conf.d/hilera.fish`. The line adds `~/.local/bin` to `PATH` if it is not there, and it ends with "added by Hilera". For another shell, the window tells you one time to add the folder.

The app must have the name "Hilera". If you select "Keep Both" in Finder, the new copy gets another name, for example "Hilera 2". This copy does not add the command, and it shows a message that tells you what to do.

An app with another `HILERA_DIR` does not change the link or the shell.

If Hilera is already installed, the app in the DMG file does not replace it. "Updates" tells you how the app installs a new version. Version 0.1.0 cannot do this, so you must replace it by hand one time. To change the version by hand, quit Hilera and drag the app from the DMG file to the Applications folder. Jobs that run or wait continue with the old version.

To remove Hilera, delete the app, the link `~/.local/bin/hilera` and the line in the file of your shell. The folder `~/Library/Application Support/hilera` has the data of the queue.

To compare the download with the checksum of the release, download `SHA256SUMS` from the [release page](https://github.com/fslzrr/hilera/releases/latest) to the same folder and run `shasum -a 256 -c SHA256SUMS`.

On Linux, or to change the code, build Hilera from source. "Build from source" tells you how.

## Updates

If a newer release exists, the window shows a button, for example "Update to 1.2.0". When you click it, the app downloads the new version, installs it and opens it again. The command `hilera` then has the new version too. Jobs that run or wait continue with the old version and end normally.

Before the app replaces itself, it makes sure that the new version has the certificate of the developer, that Apple notarized it and that it has the expected version. If a step fails, the window shows the reason, and the old version stays. This also occurs if you cannot change the folder of the app. The app never asks for a password.

To find a new release, the app contacts `api.github.com` at its start and then one time per day. Without an answer, it tries again after one hour and shows no error. The request has no data about you or your jobs, but GitHub sees your IP address. The download comes from `github.com` and its file servers, and it starts only after your click.

To turn this off, click "Updates: on" at the top of the window. The button then shows "Updates: off", and the app does not contact GitHub. You can also make the empty file `updates-off` in the data folder, which is `~/Library/Application Support/hilera` on macOS.

In these cases, the app does not replace itself:

- If Homebrew installed Hilera, the window shows the command for the update.
- If you built Hilera from source, for example on Linux, the button opens the page of the release.
- An app in another folder than `/Applications` or `~/Applications` and an app with another `HILERA_DIR` do not look for updates.

The app uses the program `curl`. It does not use the proxy of the system settings. If your network needs a proxy, download the new version by hand.

## Use

```sh
hilera "<ticket and purpose>" <command> [arguments]
hilera --low "<job>" <command>   # goes after the normal jobs
hilera --short "<job>" <command>      # has simpler rules to run beside the active job
hilera --exclusive "<job>" <command>  # runs alone, for example to measure time
hilera status                    # shows the active jobs and the waiting jobs
hilera cancel "<job>"            # stops a waiting or active job
hilera dashboard                 # opens a window that shows the queue
hilera --version                 # shows the version
```

Do not use `kill -9` to stop a job, because its command then continues to run.

## Two jobs at the same time

A job does not wait for the active job if the computer has room for both. Two jobs at most run at the same time. A job starts beside the active job if all of these are true:

- The active job runs for 10 seconds or more, because the start of a build uses few cores.
- 25% of the CPU cores or more were free for the last 2 seconds.
- The memory pressure is normal, and 2 GB of memory or more are available. If one of the last 5 runs of the same job used more than 2 GB, that much must be available.
- The two jobs run in different folders, and no folder contains the other one. Two jobs in one folder can change the same files. This rule does not apply to a short job.

The first job in the queue that fits starts. It can pass a job that does not fit, but it does not pass an exclusive job or a job that waited 20 minutes. If the first of the two jobs ends, the other one counts as the active job, and the same rules apply to the next job. The queue measures only before a start. If a job needs more cores or memory later, both jobs continue and can become slower.

A replay of 482 real jobs compared this rule with the rule before it, which let only short jobs run beside the active job. It assumed that each job runs 25% slower while two jobs run. The total wait fell from 4.0 to 1.3 hours, and the run times grew by 0.2 hours. The replay knew only the mean CPU use of each job, so the real gain can be smaller.

## Short and exclusive jobs

A short job starts before the longer jobs that wait for room, and it can pass every waiting job. The queue knows in two ways that a job is short:

- From earlier runs: at least 2 of the last 5 runs of the same job passed, and none of these 5 runs took more than 60 seconds. A failed or canceled run that took longer counts too.
- From the option `--short`. The queue ignores this option if the last run of the same job took more than 2 minutes. The job then shows a message.

Two jobs are the same if they run in the same folder and have the same command, or the same name and the same script file. For a general tool such as `cargo`, the name is not enough. The queue uses only the jobs in the log.

If more than one short job waits, they start in the order of the queue. A short job in the second place does not delay the next job in its first 2 minutes: when the active job ends, the next job starts without a measurement, also if the short job still runs. A short job can still make the other job slower. The queue does not compare the folders of a short job, so do not use `--short` for a job that changes files that the active job uses.

The queue never stops a short job that takes longer than expected. But if it already ran for 2 minutes when the active job ends, the next job starts only if the computer has room, if the short job ends, or if the short job ran for 20 minutes. Its run time counts for the next estimate.

An exclusive job always runs alone. It waits until all active jobs end, and no other job starts while it runs. While it waits, a short job can still start beside the active job, but a longer job behind the exclusive job cannot. `hilera status` shows the job in the main place first. If that job ends and the exclusive job is the first one in the queue, no other job starts before the exclusive one. If you use `--exclusive` and `--short` together, `--exclusive` wins. The option does not stop builds outside the queue. In a command of another job, `--exclusive` has no effect if that job is not exclusive. The queue then shows a message.

To change the rule for the jobs of one shell or script, set `HILERA_BESIDE`:

- `auto`: the rule above. This is the default.
- `always`: a job does not measure the computer before it starts beside another one. It can pass jobs that must measure. The rule for the folders stays.
- `never`: a job never starts beside another one. A job of another caller can still start beside it.

## Cores of a job

The queue tells each job how many CPU cores it can use. The variable `HILERA_CORES` has this number:

| Job | Cores |
| --- | --- |
| A short job that starts beside the active job | a quarter, rounded up |
| A longer job that starts beside the active job | half, rounded up |
| An exclusive job | all |
| Any other job, also with `--short` or `--low` | all without a fifth, which is rounded down |

For example, a normal job gets 8 of 10 cores, a short job beside another one gets 3, and a longer job beside another one gets 5. A quarter is also the part of the cores that must be free before a job starts beside another one. A longer job gets more than that, because it can still run when the other job ends.

The fifth is for your apps. It helps them only if the command uses the number. On a computer with fewer than 5 cores, the fifth is 0, so a normal job gets all cores. The limit made a build of hilera about 15% longer (median of 5 pairs of builds, on a computer that was not quiet). An exclusive job can measure time, so it gets all cores.

A job gets the number only once, when it starts. The number does not change if another job starts or ends later. The active job therefore does not get fewer cores for a second job: the second job can end soon, but a lower number would slow down the active job until its end. While both jobs run, they can together ask for more cores than the computer has.

A job can take longer with fewer cores. If a run takes more than 60 seconds, the queue no longer knows from the earlier runs that the job is short.

The number is only a request. The queue does not stop a command that uses more cores.

The queue does not change the priority of a job. macOS ignores the value of `nice` when it divides the cores (measured on macOS 26 with an M1 Pro). Its class `utility` works, but it made a build 1.2 to 2.5 times as long.

If a job gets fewer than all cores, the queue also sets `CARGO_BUILD_JOBS` to the number. A `cargo build` in the queue therefore uses it without a change of the command. The variable wins over the value `build.jobs` of a Cargo configuration file, also if that value is lower. If a job gets all cores, the queue does not set the variable, because Cargo then uses all cores or the value of the file.

The queue does not set `RUST_TEST_THREADS`, because some projects set it in a Cargo configuration file to run their tests one at a time. The tests of `cargo test` therefore use all cores, unless the command limits them. A script can do this:

```sh
cores=${HILERA_CORES:-$(getconf _NPROCESSORS_ONLN)}
cargo test -- --test-threads "$cores"
```

Do not use `--test-threads` like this in a project that must run its tests one at a time. The option wins over the configuration file of the project.

If the caller already set `CARGO_BUILD_JOBS`, its value stays. To choose the number for one job, set `HILERA_CORES` before the call. `CARGO_BUILD_JOBS` then gets that number too:

```sh
HILERA_CORES=4 hilera "<job>" cargo build
```

In a command of another job, this changes only `HILERA_CORES`. Set `CARGO_BUILD_JOBS` there too.

`xcodebuild` does not know these variables, so a script must pass the value. As above, the second part of the first line is for a run outside the queue:

```sh
cores=${HILERA_CORES:-$(getconf _NPROCESSORS_ONLN)}
xcodebuild build-for-testing -scheme "<scheme>" -destination "id=<device ID>" -jobs "$cores"

workers=$((cores / 3))
[ "$workers" -ge 1 ] || workers=1
xcodebuild test-without-building -scheme "<scheme>" -destination "id=<device ID>" \
  -maximum-parallel-testing-workers "$workers"
```

`-jobs` limits only the build tasks, not the tests. `-maximum-parallel-testing-workers` is only a limit: the scheme still decides if the tests run in parallel. Each test worker for iOS has its own simulator, which can use more than one core and a lot of memory. The example therefore allows one worker for each 3 cores. On a computer with 10 cores, this is 3 workers for an exclusive job, 2 for a normal job, and 1 for a short job beside another one. Measure your tests to find a better number.

## Files

- `hilera`: the program that this Mac uses. It is not in git, and it needs no other file of this folder. "Build from source" tells you how.
- `crates/hilera`: the command-line tool in Rust.
- `crates/hilera-core`: the Rust library that the command-line tool and the app share.
- `crates/hilera-app`: the window and the tray icon, with GPUI. Only the commands `hilera dashboard` and `hilera app` use it. Its folder `fonts` has the two fonts of the window, Instrument Sans and Sometype Mono, with their licenses. The program contains these fonts.
- `macos`: the icon and the other files of `Hilera.app`, with the script `make-app.sh` that makes this app and the script `make-dmg.sh` that makes the files of a release. If you change `Hilera.svg`, run `macos/make-icon.sh`. It needs `rsvg-convert`.
- `about.toml` and `about.hbs`: the configuration of `cargo about`, which lists the licenses of the dependencies for a release. The text of the font license is in `about.hbs`.
- `RELEASING.md`: the steps to make a release.

## The window

On macOS, open the app "Hilera" from Spotlight, Finder or the Dock. You can also use the command `hilera dashboard`, which works on Linux too. Both ways open the same app: if it already runs, it shows its window.

The command `hilera dashboard` starts the app and returns when the window is open. The app continues to run after the terminal or the agent that started it ends. If the app already runs, the command shows the window of that app. Each queue has one app and one tray icon at most.

If the window cannot open, the command shows the reason, and its exit code is 1. This occurs on a Linux computer without a display, and with a program that was built without the app. If there is no window after 60 seconds, the command stops the new app and fails too. If an app already runs but does not show its window within 55 seconds, the command fails and that app continues.

The command `hilera app` does the same, but it runs until you quit the app, and the terminal shows the messages of the app. Use it to find a problem, or to start the app with a service manager. `hilera dashboard` starts this command in the background.

On macOS, both commands use `Hilera.app` if it is in `~/Applications` or `/Applications` and has the same program, as a copy or through a link. The Dock then shows its name and its icon. To keep the app in the Dock, right-click its icon and click "Options" and then "Keep in Dock". An app for another `HILERA_DIR` does not use `Hilera.app`, because a click on "Hilera" must always open the default queue. The Dock then shows the name `hilera` and the icon of a command-line program.

On Linux with Wayland, an app cannot put its own window in front. If the window is behind another one, the desktop can only mark it.

The window shows the active jobs, the waiting jobs, the finished jobs of the last 7 days and the CPU use of the computer in the last 30 minutes. If heavy work runs outside the queue, the window shows a warning. To see the thread, branch, folder and command of a job, click the job. Only active and waiting jobs show a branch.

A warning about work outside the queue shows the command, its process number, its folder and its thread, if the thread is known. A command gives a warning in two cases:

- It is `xcodebuild`. The warning comes at the next measurement.
- It used 30% of the CPU cores or more, as the mean value of the last 30 seconds. This is 3 of 10 cores. On a computer with fewer than 5 cores, the limit is 1.5 cores, or 0.8 with only one core. On a computer with 5 cores or more, a command that uses all cores gives a warning after about 10 to 15 seconds. The warning goes away at most 35 seconds after the work ends.

A command counts together with the child processes in its process group. If a tool starts each of its child processes in a new group, each group counts alone. Such a tool can use many cores without a warning.

The jobs of the queue and all simulators give no warning. But if a job uses a server that ran before it, for example a Gradle daemon, the work of this server can give a warning. If a script starts a job, its own child processes that live only a few seconds do not count until 60 seconds after the job. Apps and services, for example a browser, usually give no warning, because they do not run in the folder of a project. The window therefore also ignores heavy commands that you start directly in your home folder, below `~/Library` or in a folder of the system. It does not see processes of another user, for example of `sudo`.

To copy the branch, the folder or the command of a job, click "Copy" beside it. The button then shows "Copied" for 2 seconds. The window shows your home folder as "~", but the copy has the full path. A copied command also has quotes where a shell needs them, so that you can paste it into a terminal. These buttons always accept a click, also when the list moves, because a wrong copy changes no job. On Linux, a copied text can be gone after you quit the app.

To cancel an active or waiting job, click the job and then click "Cancel Job". If the job is active, the window asks you first. The app does not wait for the end of the job, so you can continue to use the window. When the list moves, the buttons that cancel a job ignore the mouse for 0.7 seconds, so that you cannot cancel a wrong job. Each click in this time starts the 0.7 seconds again.

The app also has an icon in the tray, which is the menu bar on macOS. Its menu shows each active job, the time that this job still needs, and the number of waiting jobs. If you close the window, the app continues to run. To open the window again, click "Open Window" in the menu of the icon. On macOS, you can also click the app in the Dock.

To quit the app, click "Quit Hilera" in the menu, or press Command-Q on macOS or Control-Q on Linux in the window. The queue and its jobs then continue.

To close the window, press Command-W on macOS or Control-W on Linux.

Some Linux desktops with Wayland, for example GNOME, do not draw a title bar for the window. The app then draws its own title bar, with the name of the app and a close button. To move the window, drag this bar. To maximize the window or to restore its size, double-click the bar. To open the menu of the desktop for the window, right-click the bar. The edges of the window then do not change its size. On GNOME, you can change the size with the Super key and the middle mouse button.

On Linux, some desktops do not show the icon, for example GNOME without an extension for tray icons. The app then quits when you close the window. If the panel with the icon or D-Bus stops while the window is closed, the app opens the window after 10 seconds.

The window shows a change of the queue immediately. Every 5 seconds, it measures the computer and the active jobs, and looks for heavy work outside the queue. If the window is closed and no job runs or waits, it does this only every 15 seconds, to use less CPU time. When you open the window or a job comes, it measures immediately if the last measurement is more than 5 seconds old. The points in the chart are then farther apart for the time with a closed window. Work of short child processes in this time gives no warning. The same is true if the computer is so slow that two measurements are more than 7.5 seconds apart. The chart of the CPU use starts when the app starts. Each CPU use is the mean value since the last measurement. A finished job shows its CPU time and its highest memory. Jobs of older versions do not have these values.

If a job ran beside another one, its bar in the charts is on top of the lower half of the other bar. The expected starts do not include that a job can start earlier beside another one.

The text above the chart describes the last measurement of the computer:

- "The computer has room": 10% of the CPU cores or more are free, and the memory is sufficient.
- "The computer is busy": less than 10% of the cores are free, or the memory is low.
- "The computer is overloaded": the memory is very low.

On macOS, the system itself tells if the memory is low or very low. On Linux, the memory is low if some tasks waited for memory in 10% or more of the time since the last measurement. It is very low if all tasks waited at the same time for that long. If a Linux system does not measure these waits, the memory is low below 10% of available memory and very low below 5%.

In a container with a limit for its cores or its memory, the window still shows the values of the whole computer.

The list of finished jobs and the expected times use all jobs of the last 7 days.

## Build from source

This section is for developers. You need Rust. If `hilera` is missing, or if you want a new version, run these commands in `~/Development/hilera`, the main folder of the repository:

```sh
cargo build --release --locked
cp target/release/hilera hilera.new
mv hilera.new hilera
```

The `mv` command replaces the program in one step. Jobs that run or wait continue with the old version. The same is true for the app, so quit it and open it again. Processes of an older version still work with the new version. Very old versions cannot show or cancel a job that runs beside another one, and they never start one. Versions that let only short jobs run beside another one can start a job beside a longer job in the second place without a measurement and also in the same folder. A longer job of the new version can pass an exclusive job that already waits with such a version. If the first waiting job has such a version, it can keep new jobs from starting beside a longer job in the second place, for 20 minutes at most. A pull of the repository does not update `hilera`.

On macOS, run this command one time to make `Hilera.app`:

```sh
macos/make-app.sh hilera ~/Applications
```

The app has a link to the program `hilera` in this folder and no copy of it. An update of `hilera` therefore also updates the app. Run the command again only if you move this folder, if the files in `macos` change, or if Finder must show the new version number. To remove the app, delete `~/Applications/Hilera.app`. The queue does not need it.

To move from your own build to a release, first quit Hilera and delete `~/Applications/Hilera.app` and the link `~/.local/bin/hilera`. Then follow the steps in "Install". Both versions use the same queue, so no job and no history gets lost.

On Linux, the build needs a C compiler and these packages of Debian or Ubuntu: `pkg-config`, `libfontconfig-dev`, `libxkbcommon-dev` and `libxkbcommon-x11-dev`. On a server without a display, use this build command. It makes a program without the window, and it does not need these packages:

```sh
cargo build --release --locked -p hilera --no-default-features
```

To keep a way back, copy `hilera` to another name before you replace it. To go back, copy that file to `hilera.new` and run the `mv` command.

## Details

To try a change, set `HILERA_DIR` to an empty folder and start `cargo run -- "<job>" <command>`.

To cancel a waiting or active job, give its name or the process number of its queue process to `cancel`.

The command returns when the job and its child processes ended. A process that fully detaches from the job, as a daemon does, continues to run. The same is true for a process of another user, for example a command that the job starts with `sudo`. If `sudo` is the command of the job itself, `cancel` waits until it ends. To find child processes in other process groups, the queue uses `ps`. If `ps` cannot run or gives no answer for 5 seconds, the job shows a message and these processes can continue to run. If the stop cannot reach the command itself for 5 seconds, the job shows the message "cannot stop the command" and the reason. It shows this message only once. If other processes in the process group of the command still accept signals, the message can come only after the queue tries to end the command by force. The exit code of the canceled job is usually 143, or 137 if the queue ended it by force. A command that handles the stop signal can give another exit code. If two jobs have the same name, `cancel` stops none of them and shows their process numbers. The exit code of `cancel` is 1 if it finds no job or more than one job. It does not find a command that still runs after `kill -9` of its queue process.

The queue runs the waiting jobs in this order:

1. Jobs that waited 20 minutes or more, normal and low. The job that came first runs first.
2. Other normal jobs, in the order in which they came.
3. Other low jobs, in the order in which they came.

A wait can still be longer than 20 minutes. A job never interrupts an active job, and other jobs that waited 20 minutes can be before it. `status` and the window show the waiting jobs in this order. A job that starts beside the active job does not always wait for the jobs before it. "Two jobs at the same time" has the rules.

The expected run time of a job does not change the order. A replay of 430 real jobs, with run times estimated from earlier runs, compared three orders. "Short jobs first" includes the limit of 20 minutes:

| | No limit | Limit only | Limit and short jobs first |
| --- | --- | --- | --- |
| Total wait | 24.4 h | 23.3 h | 23.2 h |
| Normal job, median wait | 149 s | 179 s | 115 s |
| Normal job, longest wait | 17 min | 23 min | 26 min |
| Low job, longest wait | 104 min | 35 min | 35 min |

With the real arrival times, the limit gives almost all of the gain in the total wait. The estimates are weak, because runs of the same script can take very different times. Short jobs first still gives normal jobs a shorter median wait, but a longer maximum.

The result for the total wait depends on the exact arrival times. The replay also ran with small random changes to them, 40 times for each size of change. Short jobs first then saved 0.1 to 0.5 h more than the limit only for changes of up to 1 minute, and 1.4 h for changes of up to 5 minutes. These are mean values.

More details of the queue:

- Before a job waits, the queue makes sure that its command exists and can run. If not, the job fails immediately with exit code 127, and the event log does not get an entry. A command that an earlier job creates must therefore exist before you add the job. The queue does not read scripts: if the interpreter in the `#!` line is missing, the job fails only after the wait.
- If a command still runs 60 seconds after a stop signal, the queue ends it by force. If the system refuses this, for example because the command became root, the queue tries again when the system accepts signals for the command. Child processes that still run after the command ends get 60 more seconds.
- `cancel` cannot be the name of a job, unless an option such as `--low` comes before it.
- A waiting job looks every 0.05 seconds if a file of the queue changed, so the next job usually starts less than 0.1 seconds after the end of a job. It also looks at the whole queue every 0.5 seconds, because the end of a command after `kill -9` of its queue process changes no file.
- A waiting job holds a file lock on its ticket. A ticket of a killed job cannot block the queue.
- A stop signal at the start of a job does not get lost.
- After `kill -9` of an active queue process, its command and the child processes keep the place of the job until they end. The next job for that place waits. The rules for a second job also apply to such a command: the next job starts beside a long one only if the computer has room, and beside a short one in the second place also without a measurement in its first 2 minutes and after 20 minutes. To find these processes, use `lsof ~/Library/"Application Support"/hilera/queue/lock`. For a job that ran beside another one, the file is `beside-lock`. After a normal end, a background process of the command does not block the queue. A command that closes the files it inherits, for example `sudo`, does not keep the lock.
- The exit code is 2 if the arguments are wrong, and 127 if a nested command cannot start.

The code that differs per operating system is in `crates/hilera-core/src/sys`.

## CPU time and memory of a job

The queue process measures its job every 2 seconds, also if the app does not run. At the end of the job, it writes two values to the `ended` event of the log:

- `cpu_time`: the CPU time of the job in seconds. It includes processes that ended between two measurements, because the system adds their time to the parent process. In some cases the parent does not get this time, and the part after the last measurement is missing: if the parent ends first, for example after a cancel, if it does not wait for the process, or if it starts another program with `exec`. For a simulator, this part is always missing. After a cancel, the value also has the time that the queue used to find the child processes of the job.
- `peak_memory`: the highest measured memory in bytes. A shorter peak of many processes together can be missing. The value is never below the highest resident memory of the largest single child process that ended. On macOS, this is the memory that Activity Monitor shows. On Linux, it is the sum of the resident memory, so memory that processes share counts more than one time.

In the log, the `queued` event has `short` or `exclusive` with the value 1 for such a job. The `started` event has `beside` with the value 1 if the job started beside another one.

An event of an older version does not have `cpu_time` and `peak_memory`. An event also does not have them if the command did not start.

macOS starts the processes of a simulator, so they are not child processes of the job. A simulator counts as a part of a job if a process of the job has the device ID of the simulator in its command. For example, `xcodebuild -destination id=<device ID>` and `simctl boot <device ID>` do this. The simulator then counts until the end of the job. If it was open before the job, only the CPU time from the first measurement on counts.

The programs that draw the picture of all simulators, for example `SimRenderServer`, are not a part of one simulator, so they do not count.

This rule also works if other simulators are open. A job that never writes the device ID in a command, for example because it uses `simctl launch booted`, is measured without its simulator. To count it, add the device ID to the command of the job. If a command with the ID runs for less than 2 seconds, the queue can miss it. If two jobs name the same simulator, it counts for both.

Processes of another user, for example of `sudo`, count on macOS only after they end, and only their CPU time.

## Rust checks

GitHub Actions runs these checks on macOS and Linux for each pull request and each push to `main`. To run them on your computer, use these commands in the main folder of the repository:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo build --workspace --locked
cargo clippy -p hilera --locked --no-default-features -- -D warnings
cargo test --workspace --locked --no-fail-fast
```

A test draws the window with sample facts. To see the picture on macOS, set `HILERA_PICTURE` to the path of a new PNG file and run `cargo test -p hilera-app window`.

## Data and configuration

| Variable | Default | Content |
| --- | --- | --- |
| `HILERA_DIR` | `~/Library/Application Support/hilera/queue` | tickets, locks, active jobs and number of the app process |
| `HILERA_LOG` | `~/Library/Application Support/hilera/events.jsonl` | events of all jobs, for the history |

On Linux, the data folder is `~/.local/state/hilera`. If `$XDG_STATE_HOME` is set, it replaces `~/.local/state`.

If you change `HILERA_DIR` while jobs run, the jobs in the two folders do not know each other. Each user has a separate queue. The variable `HOME` selects the queue. If a script or `sudo` changes `HOME`, its jobs use another queue.

An agent in a sandbox needs permission to write to `~/Library/Application Support/hilera`. Without it, the job fails immediately with the message "cannot write to" and the folder. On 2026-12-19, all agents that used this queue ran without a sandbox.

At the end of a job, the queue moves old events if the log has a job from more than 14 days ago. This is about one time per week. A job of another user, for example with `sudo`, does not move events:

- The old log file gets a name with a number, for example `events.1.jsonl`, in the same folder. You can delete these files. To find the newest file, use the modification date and not the number, because a move can use the number of a deleted file again.
- The new log file has all jobs of the last 7 days and each job that still waits or runs. The old file has these jobs too. If you read both files, use the `id` to ignore the second copy.
- The window still shows the history of the last 7 days. The usual run times come only from the jobs in the log.

To test a change without the real queue, set `HILERA_DIR` to an empty folder. The event log then goes into that folder too. `hilera dashboard` opens a separate app for that folder.

## Callers

On the computer of the developer, `~/.local/bin/hilera` is a link to the program in `~/Development/hilera`. Scripts and agents, for example in Reprise, call this link.

The scripts `check-before-push.sh`, `sim-run.sh` and `light-tests.sh` are specific to Reprise and stay in `~/Development/reprise-docs/claude/tools`.

## License

Hilera has the [MIT license](LICENSE). The app also contains the licenses of its dependencies, in `Hilera.app/Contents/Resources/Licenses.html`.
