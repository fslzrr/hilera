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
        if lock and self.waiting():
            lock.close()
            return None
        return lock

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


def take(file, how=fcntl.LOCK_EX):
    try:
        fcntl.flock(file, how | fcntl.LOCK_NB)
        return True
    except BlockingIOError:
        return False


def say(text):
    print(time.strftime("%T ") + text, flush=True)


def hold_log(log):
    """After a job, hilera can still move old events. This waits for the end of that move."""
    while os.path.exists(log):
        file = open(log)
        fcntl.flock(file, fcntl.LOCK_EX)
        if os.path.exists(log) and os.path.samestat(os.fstat(file.fileno()), os.stat(log)):
            return file
        file.close()


def move_logs(old, new):
    """Moves all log files. The result has the moves, for a way back."""
    held = hold_log(old.log)
    moved = []
    for number, path in old.logs().items():
        os.rename(path, new.log_path(number))
        moved.append((path, new.log_path(number)))
    if held:
        held.close()
    return moved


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
        command = subprocess.run(["/bin/ps", "-o", "command=", "-p", pid], capture_output=True, text=True).stdout
        if "mac-queue-dashboard.py" in command:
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
    if os.path.islink(link) and os.readlink(link) == new.program:
        sys.exit("mac-queue already uses %s." % new.program)
    test_program(args.checkout, new, args.pull)
    if new.logs():
        sys.exit("These files must not exist before the switch: " + ", ".join(new.logs().values()))

    old_lock = old.hold_if_idle()
    if not old_lock and args.wait:
        say("A job runs or waits. This waits for a moment without jobs.")
    while not old_lock:
        if not args.wait:
            sys.exit("A job runs or waits. Nothing changed.")
        time.sleep(0.2)
        old_lock = old.hold_if_idle()
    new_lock = new.hold_if_idle()
    if not new_lock:
        sys.exit("The queue in %s has a job. Nothing changed." % new.dir)

    # An interruption in the middle leaves the two queues mixed.
    for name in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
        signal.signal(name, signal.SIG_IGN)
    say("No job runs or waits. The switch starts.")
    moved = []
    try:
        moved = move_logs(old, new)
        change_program(args.checkout, new.program, args.pull)
    except BaseException as error:
        for before, after in moved:
            # A job that came in this second already made a new log.
            if os.path.exists(before):
                append(before, after)
            os.rename(after, before)
        sys.exit("The switch failed, and the old tool stays: %s %s" % (error, getattr(error, "stderr", "") or ""))
    say("mac-queue uses %s now. Moved log files: %d." % (new.program, len(moved)))

    # A job can come to the old queue just before the change. It runs there, and the new queue waits.
    time.sleep(SETTLE)
    old_lock.close()
    old_lock = old.hold_if_idle()
    if not old_lock:
        say("A last job came to the old queue. The new queue waits for it.")
    while not old_lock:
        time.sleep(0.5)
        old_lock = old.hold_if_idle()
    if os.path.exists(old.log):
        append(old.log, new.log)
        os.remove(old.log)
    new_lock.close()
    say("The new queue is open.")

    # The dashboard inherits an ignored signal, and nobody could then stop it.
    for name in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
        signal.signal(name, signal.SIG_DFL)
    if stop_dashboard():
        time.sleep(1)
        subprocess.run([link, "dashboard"], env=dict(os.environ, MAC_QUEUE_NO_BROWSER="1"), check=True)


def append(source, target):
    with open(source, "rb") as file:
        lines = file.read()
    fd = os.open(target, os.O_WRONLY | os.O_APPEND | os.O_CREAT, 0o600)
    os.write(fd, lines)
    os.close(fd)


main()
