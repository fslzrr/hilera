#!/usr/bin/python3
"""Switches "mac-queue" between hilera and the old Perl tool. Only for macOS.

Use:
  switch-queue.py hilera           from the Perl tool to hilera
  switch-queue.py perl             back to the Perl tool
Options:
  --wait             wait for a moment without jobs. Without it, the script stops if there is a job.
  --checkout <path>  the folder with "mac-queue", if it is not the folder of this script
  --pull             get the new "mac-queue" with "git merge --ff-only origin/main" in that folder
  --old-dir <path>   another queue folder of the Perl tool, for tests

Each tool has its own folder, so jobs of the two tools can run together. To prevent that, this script
holds the lock of the old queue and of the new queue during the switch. New jobs wait for it.

Run it in a terminal without a time limit. If something stops it in the middle, run it again with the
same arguments. It then finishes the switch. It does the same if "mac-queue" changed without it.
"""
import argparse, fcntl, os, re, signal, subprocess, sys, tempfile, time

HOME = os.path.expanduser("~")
DATA = os.path.join(HOME, "Library/Application Support/hilera")
SETTLE = 3


class Tool:
    def __init__(self, name, program, folder, log):
        self.name, self.program, self.dir, self.log = name, program, folder, log

    def lock(self):
        """Opens the lock file. The result is None if a job runs."""
        os.makedirs(self.dir, exist_ok=True)
        file = open(os.path.join(self.dir, "lock"), "a")
        if take(file):
            return file
        file.close()

    def waiting(self):
        return [t for t in os.listdir(self.dir) if re.match(r"[01]-[\d.]+-\d+$", t) and self.is_live(t)]

    def runs(self):
        """Tells if the Perl tool has an active job, also if macOS deleted its lock file."""
        if self.name != "perl":
            return False
        try:
            with open(os.path.join(self.dir, "active"), errors="replace") as file:
                pid = file.read().split("\t")[0]
        except FileNotFoundError:
            return False
        return pid.isdigit() and re.match(r"\S*perl\S* .*mac-queue", command_of(pid)) is not None

    def is_live(self, ticket):
        if self.name == "hilera":
            try:
                with open(os.path.join(self.dir, ticket)) as file:
                    return not take(file, fcntl.LOCK_SH)
            except FileNotFoundError:
                return False
        try:
            os.kill(int(ticket.rsplit("-", 1)[1]), 0)
        except ProcessLookupError:
            return False
        except PermissionError:
            pass
        return True

    def hold_if_idle(self):
        """Takes the lock if no job runs or waits."""
        lock = self.lock()
        if lock and (self.runs() or self.waiting()):
            lock.close()
            return None
        return lock

    def waiting_or_active(self):
        lock = self.hold_if_idle()
        if lock:
            lock.close()
        return lock is None

    def logs(self):
        """The log and its old files, as {number or "": path}."""
        stem, found = self.log[:-len(".jsonl")], {}
        folder = os.path.dirname(self.log)
        for name in os.listdir(folder) if os.path.isdir(folder) else []:
            path = os.path.join(folder, name)
            m = re.match(re.escape(stem) + r"(\.\d+)?\.jsonl$", path)
            if m:
                found[m.group(1) or ""] = path
        return found

    def log_path(self, number):
        return self.log[:-len(".jsonl")] + number + ".jsonl"


def command_of(pid):
    return subprocess.run(["/bin/ps", "-ww", "-o", "command=", "-p", pid], capture_output=True, text=True).stdout


def take(file, how=fcntl.LOCK_EX):
    try:
        fcntl.flock(file, how | fcntl.LOCK_NB)
        return True
    except BlockingIOError:
        return False


def say(text):
    """Nobody has to read the output. A closed output must not stop the switch in the middle."""
    try:
        print(time.strftime("%T ") + text, flush=True)
    except OSError:
        pass


def hold_log(log):
    """After a job, hilera can still move old events. This waits for the end of that move. It must not
    wait forever, because no job can start during that time."""
    end = time.monotonic() + 30
    while os.path.exists(log):
        file = open(log)
        while not take(file):
            if time.monotonic() > end:
                raise TimeoutError("another process holds a lock on " + log)
            time.sleep(0.1)
        if os.path.exists(log) and os.path.samestat(os.fstat(file.fileno()), os.stat(log)):
            return file
        file.close()


def move_logs(old, new):
    """Moves all log files. If a file exists in both places, nothing gets lost. A second call continues
    after an interruption."""
    held = [hold_log(old.log)]
    try:
        # After an interruption, both names can belong to one file. A second lock on it never comes.
        if not (held[0] and os.path.exists(new.log) and os.path.samefile(old.log, new.log)):
            held.append(hold_log(new.log))
        for number, path in old.logs().items():
            move_log(path, number, old, new)
    finally:
        for file in held:
            if file:
                file.close()


def move_log(path, number, old, new):
    target = new.log_path(number)
    try:
        # Unlike a rename, this never replaces a file.
        os.link(path, target)
    except FileExistsError:
        pass
    if os.path.samefile(path, target):
        os.remove(path)
    elif number:
        free = 1
        while os.path.exists(new.log_path(".%d" % free)) or os.path.exists(old.log_path(".%d" % free)):
            free += 1
        os.rename(path, new.log_path(".%d" % free))
    else:
        # Waiting jobs can write to the target, so this only adds lines.
        append_and_remove(path, target)


def append_and_remove(source, target):
    with open(source, "rb") as old, open(target, "ab") as new:
        new.write(old.read())
        new.flush()
        os.fsync(new.fileno())
        os.remove(source)
        # A process that opened the file before can still write to it.
        time.sleep(0.5)
        new.write(old.read())


def git(checkout, *args):
    return subprocess.run(["git", "-C", checkout, *args], check=True, capture_output=True, text=True).stdout.strip()


def change_program(checkout, program, pull):
    if pull:
        git(checkout, "merge", "--ff-only", "origin/main")
    else:
        draft = os.path.join(checkout, ".mac-queue.new")
        if os.path.lexists(draft):
            os.remove(draft)
        os.symlink(program, draft)
        os.replace(draft, os.path.join(checkout, "mac-queue"))


def test_program(checkout, new, pull):
    """Stops before the switch if something is missing."""
    if pull:
        if git(checkout, "branch", "--show-current") != "main" or git(checkout, "status", "--porcelain", "-uno"):
            sys.exit("The checkout must be on main, without changes.")
        git(checkout, "fetch", "-q", "origin", "main")
        git(checkout, "merge-base", "--is-ancestor", "HEAD", "origin/main")
        if git(checkout, "show", "origin/main:mac-queue") != new.program:
            sys.exit("origin/main does not have the new mac-queue yet. Merge the pull request first.")
    program = os.path.join(checkout, new.program)
    with tempfile.TemporaryDirectory() as folder:
        env = dict(os.environ, MAC_QUEUE_DIR=folder)
        for name in ("MAC_QUEUE_LOG", "MAC_QUEUE_HELD"):
            env.pop(name, None)
        done = subprocess.run([program, "Test before the switch", "true"], env=env, capture_output=True, text=True)
        if done.returncode:
            sys.exit("%s does not work: %s" % (program, done.stderr))


def stop_dashboard():
    """The open server knows only the old folder. The result tells if there was one."""
    port = os.environ.get("MAC_QUEUE_PORT", "4177")
    pids = subprocess.run(["/usr/sbin/lsof", "-nP", "-t", "-iTCP@127.0.0.1:" + port, "-sTCP:LISTEN"],
                          capture_output=True, text=True).stdout.split()
    stopped = False
    for pid in pids:
        if "mac-queue-dashboard.py" in command_of(pid):
            os.kill(int(pid), signal.SIGTERM)
            stopped = True
    return stopped


def main():
    parser = argparse.ArgumentParser(usage=__doc__)
    parser.add_argument("to", choices=["hilera", "perl"])
    parser.add_argument("--wait", action="store_true")
    parser.add_argument("--pull", action="store_true")
    parser.add_argument("--checkout", default=os.path.dirname(os.path.realpath(__file__)))
    parser.add_argument("--old-dir", default="/tmp/reprise-mac-queue")
    args = parser.parse_args()
    if any(os.environ.get(name) for name in ("MAC_QUEUE_DIR", "MAC_QUEUE_LOG", "MAC_QUEUE_HELD")):
        sys.exit("Remove the variables MAC_QUEUE_DIR, MAC_QUEUE_LOG and MAC_QUEUE_HELD first.")
    if args.pull and args.to != "hilera":
        sys.exit("--pull is only for the switch to hilera.")

    perl = Tool("perl", "mac-queue.pl", args.old_dir, os.path.join(HOME, "Library/Logs/reprise-mac-queue.jsonl"))
    hilera = Tool("hilera", "hilera", os.path.join(DATA, "queue"), os.path.join(DATA, "events.jsonl"))
    old, new = (perl, hilera) if args.to == "hilera" else (hilera, perl)

    link = os.path.join(args.checkout, "mac-queue")
    changed = os.path.islink(link) and os.readlink(link) == new.program
    if changed and not old.logs() and not old.waiting_or_active():
        sys.exit("mac-queue already uses %s." % new.program)
    test_program(args.checkout, new, args.pull and not changed)

    told = False
    while True:
        if changed:
            # New jobs already go to the new queue. It must stop first.
            locks = new.lock(), None
        else:
            old_lock = old.hold_if_idle()
            locks = old_lock and new.lock(), old_lock
        if locks[0]:
            break
        if locks[1]:
            locks[1].close()
        if not args.wait:
            sys.exit("A job runs or waits. Nothing changed.")
        if not told:
            say("A job runs or waits. This waits for a moment without jobs.")
            told = True
        time.sleep(0.2)
    new_lock, old_lock = locks

    # An interruption in the middle leaves the two queues mixed until the next run of this script.
    for name in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
        signal.signal(name, signal.SIG_IGN)
    if changed:
        say("mac-queue already uses %s. This finishes the switch." % new.program)
    else:
        say("No job runs or waits. The switch starts.")
        try:
            move_logs(old, new)
            change_program(args.checkout, new.program, args.pull)
        except BaseException as error:
            say("The switch failed: %s %s" % (error, getattr(error, "stderr", "") or ""))
            move_logs(new, old)
            sys.exit("The old tool stays in use, and the log files are back.")
        say("mac-queue uses %s now." % new.program)
        # A job can come to the old queue just before the change. It runs there, and the new queue waits.
        time.sleep(SETTLE)
        old_lock.close()

    old_lock = old.hold_if_idle()
    if not old_lock:
        say("The old queue still has a job. The new queue waits for it. Do not stop this script.")
    while not old_lock:
        time.sleep(0.5)
        old_lock = old.hold_if_idle()
    move_logs(old, new)
    new_lock.close()
    say("The new queue is open.")

    # The dashboard inherits an ignored signal, and nobody could then stop it.
    for name in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
        signal.signal(name, signal.SIG_DFL)
    if stop_dashboard():
        time.sleep(1)
        subprocess.run([link, "dashboard"], env=dict(os.environ, MAC_QUEUE_NO_BROWSER="1"), check=True)


main()
