#!/usr/bin/python3
"""The live page of mac-queue. Start it with: mac-queue dashboard

It only reads: the queue folder, the event log, the process list and the thread titles.
The page is visible on this Mac only. The server stops 30 minutes after the last open page.
"""
import collections, fcntl, glob, json, os, re, sqlite3, subprocess, sys, threading, time, webbrowser
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

# The same places as in crates/mac-queue-core/src/paths.rs. "mac-queue dashboard" sets both variables.
DATA = os.path.expanduser("~/Library/Application Support/hilera")
DIR = os.environ.get("MAC_QUEUE_DIR") or os.path.join(DATA, "queue")
LOG = os.environ.get("MAC_QUEUE_LOG") or os.path.join(os.environ.get("MAC_QUEUE_DIR") or DATA, "events.jsonl")
PORT = int(os.environ.get("MAC_QUEUE_PORT", "4177"))
T3_DB = os.path.expanduser("~/.t3/userdata/statev2.sqlite")
HERE = os.path.dirname(os.path.abspath(__file__))
IDLE = 30 * 60
last_request = time.monotonic()
cache = {}
# The load of the last 30 minutes, one value every 5 seconds. It is lost when the server stops.
loads = collections.deque(maxlen=360)


def cached(key, seconds, make):
    hit = cache.get(key)
    if hit and time.monotonic() - hit[0] < seconds:
        return hit[1]
    value = make()
    cache[key] = (time.monotonic(), value)
    return value


def run(*args):
    try:
        return subprocess.run(args, capture_output=True, text=True, errors="replace", timeout=5).stdout
    except (OSError, subprocess.TimeoutExpired):
        return ""


def read(path):
    try:
        with open(path, errors="replace") as f:
            return f.read().strip()
    except OSError:
        return ""


def alive(pid):
    try:
        os.kill(pid, 0)
        return True
    except PermissionError:
        return True
    except OSError:
        return False


def is_queue(file, pid, table):
    """Tells if this ticket, or the file "active", belongs to a live queue process. The folder of
    hilera stays after a restart, and an old file can then have the number of another process. So
    hilera holds a lock on its files. The Perl tool has no such lock."""
    try:
        with open(os.path.join(DIR, file)) as f:
            fcntl.flock(f, fcntl.LOCK_SH | fcntl.LOCK_NB)
    except BlockingIOError:
        return True
    except OSError:
        return False
    return alive(pid) and (pid not in table or re.match(r"\S*perl\S* .*mac-queue", table[pid][3]) is not None)


def t3_title(thread):
    def look():
        try:
            db = sqlite3.connect("file:%s?mode=ro" % T3_DB, uri=True, timeout=1)
            try:
                row = db.execute("select title from orchestration_v2_projection_threads "
                                 "where thread_id = ?", (thread,)).fetchone()
            finally:
                db.close()
            return row[0] if row else None
        except sqlite3.Error:
            return None
    return cached(("t3", thread), 30, look)


def claude_title(session):
    """The last title in the end of the session file. The files are large, so read 2 MB at most."""
    def look():
        for path in glob.glob(os.path.expanduser("~/.claude/projects/*/%s.jsonl" % glob.escape(session))):
            with open(path, "rb") as f:
                f.seek(max(0, os.path.getsize(path) - 2_000_000))
                text = f.read().decode("utf-8", "replace")
            for kind, key in (("custom-title", "customTitle"), ("ai-title", "aiTitle")):
                found = re.findall(r'"type":"%s","%s":("(?:[^"\\]|\\.)*")' % (kind, key), text)
                if found:
                    return json.loads(found[-1])
        return None
    return cached(("claude", session), 60, look)


def thread_of(job):
    if job.get("thread"):
        title = t3_title(job["thread"])
        if title:
            return {"title": title, "app": "T3 Code"}
    if job.get("session"):
        title = claude_title(job["session"])
        if title:
            return {"title": title, "app": "Claude Code"}
    return None


def inspect(pid):
    """For a job without events (started by the old mac-queue): folder, command and session."""
    def look():
        info = {"cwd": "", "session": "", "command": []}
        names = re.findall(r"^n(.*)$", run("lsof", "-a", "-p", str(pid), "-d", "cwd,1,2", "-Fn"), re.M)
        if names:
            info["cwd"] = names[0]
        for name in names:
            m = re.search(r"/claude-\d+/[^/]+/([0-9a-f-]{36})/", name)
            if m:
                info["session"] = m.group(1)
        return info
    return cached(("pid", pid), 3600, look)


def branch(folder):
    def look():
        return run("git", "-C", folder, "branch", "--show-current").strip() if os.path.isdir(folder) else ""
    return cached(("branch", folder), 30, look) if folder else ""


def kind(command):
    """The script or tool that does the work, to compare a job with earlier jobs."""
    words = [w for w in command if not w.startswith("-") and "=" not in w]
    while len(words) > 1 and os.path.basename(words[0]) in ("bash", "sh", "zsh", "nice", "env", "caffeinate"):
        words = words[1:]
        while len(words) > 1 and words[0].isdigit():
            words = words[1:]
    return os.path.basename(words[0]) if words else ""


def load_jobs():
    jobs = {}
    try:
        with open(LOG, errors="replace") as f:
            for line in f:
                try:
                    e = json.loads(line)
                    if e["event"] == "queued":
                        jobs[e["id"]] = dict(e, queued=e["t"])
                    elif e["id"] in jobs:
                        jobs[e["id"]][e["event"]] = e["t"]
                        if e["event"] == "ended":
                            jobs[e["id"]].update(code=e.get("code"), stopped=bool(e.get("stopped")))
                except (ValueError, KeyError, TypeError):
                    continue
    except OSError:
        pass
    return jobs


def processes():
    table = {}
    for line in run("ps", "-Axo", "pid=,ppid=,pcpu=,rss=,command=").splitlines():
        parts = line.split(None, 4)
        if len(parts) == 5:
            table[int(parts[0])] = (int(parts[1]), float(parts[2].replace(",", ".")), int(parts[3]), parts[4])
    return table


def family(table, root):
    children = {}
    for pid, row in table.items():
        children.setdefault(row[0], []).append(pid)
    found, todo = [], [root]
    while todo:
        pid = todo.pop()
        if pid in table and pid not in found:
            found.append(pid)
            todo += children.get(pid, [])
    return found


def steps(folder, since):
    """The steps of check-before-push.sh: one log file for each step that started."""
    found = []
    for path in glob.glob(os.path.join(glob.escape(folder), ".tmp/check/*.log")):
        try:
            s = os.stat(path)
            if s.st_birthtime >= since - 1:
                found.append((s.st_birthtime, os.path.basename(path)[:-4]))
        except OSError:
            pass
    return [{"name": n, "since": t} for t, n in sorted(found)]


def usual(jobs, k):
    times = sorted(j["ended"] - j["started"] for j in jobs.values()
                   if "ended" in j and "started" in j and j.get("code") == 0 and kind(j.get("command", [])) == k)
    return times[len(times) // 2] if k and len(times) >= 3 else None


def describe(job, jobs):
    folder = job.get("cwd", "")
    return {
        "name": job.get("name", ""), "pid": job.get("pid"), "low": bool(job.get("low")),
        "queued": job.get("queued"), "started": job.get("started"), "ended": job.get("ended"),
        "code": job.get("code"), "stopped": job.get("stopped", False),
        "folder": folder.replace(os.path.expanduser("~"), "~", 1), "branch": branch(folder),
        "command": " ".join(job.get("command", [])).replace(os.path.expanduser("~"), "~"),
        "thread": thread_of(job), "usual": usual(jobs, kind(job.get("command", []))),
    }


def state():
    now, jobs, table = time.time(), load_jobs(), processes()
    active, waiting, live = None, [], set()

    raw = read(os.path.join(DIR, "active")).split("\t", 2)
    active_pid = int(raw[0]) if len(raw) == 3 and raw[0].isdigit() and is_queue("active", int(raw[0]), table) else None
    if active_pid:
        known = [j for j in jobs.values() if j.get("pid") == active_pid and "ended" not in j
                 and abs(j.get("started", 0) - float(raw[1])) < 5]
        job = known[-1] if known else dict(inspect(active_pid), name=raw[2], pid=active_pid)
        job["started"] = float(raw[1])
        live.add(job.get("id"))
        active = describe(job, jobs)
        members = family(table, active_pid)
        active["cpu"] = round(sum(table[p][1] for p in members))
        active["memory"] = sum(table[p][2] for p in members) * 1024
        active["steps"] = steps(job.get("cwd", ""), job["started"])

    try:
        tickets = sorted(t for t in os.listdir(DIR) if re.match(r"[01]-[\d.]+-\d+$", t))
    except OSError:
        tickets = []
    for t in tickets:
        low, queued, pid = t.split("-")
        if not is_queue(t, int(pid), table) or int(pid) == active_pid:
            continue
        job = jobs.get(t) or dict(inspect(int(pid)), name=read(os.path.join(DIR, t)), pid=int(pid),
                                  low=low == "1", queued=float(queued))
        live.add(t)
        waiting.append(describe(job, jobs))

    # A job without an end whose process is gone was killed with kill -9 or by a restart.
    history = []
    for j in jobs.values():
        if j["id"] in live or ("ended" not in j and alive(j.get("pid", 0))):
            continue
        history.append(j)
    history.sort(key=lambda j: j.get("ended") or j.get("started") or j["queued"], reverse=True)

    inside = set(family(table, active_pid)) if active_pid else set()
    outside = []
    for pid, row in table.items():
        if pid not in inside and re.match(r"(\S*/)?xcodebuild(\s|$)", row[3]):
            where = inspect(pid)
            outside.append({"pid": pid, "command": row[3][:200], "thread": thread_of(where),
                            "folder": where["cwd"].replace(os.path.expanduser("~"), "~", 1)})

    return {
        "now": now, "active": active, "waiting": waiting, "outside": outside,
        "history": [describe(j, jobs) for j in history[:200] if (j.get("ended") or j["queued"]) > now - 7 * 86400],
        "load": os.getloadavg()[0], "cores": os.cpu_count(), "loads": list(loads),
    }


class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        global last_request
        # Only this Mac's own address. A website cannot read the page through another name.
        if self.headers.get("Host") not in ("127.0.0.1:%d" % PORT, "localhost:%d" % PORT):
            return self.send_error(403)
        last_request = time.monotonic()
        if self.path == "/":
            with open(os.path.join(HERE, "mac-queue-dashboard.html"), "rb") as f:
                return self.answer(f.read(), "text/html; charset=utf-8")
        if self.path == "/state":
            return self.answer(json.dumps(state()).encode(), "application/json")
        self.send_error(404)

    def answer(self, body, kind_):
        self.send_response(200)
        self.send_header("Content-Type", kind_)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *args):
        pass


def main():
    if sys.argv[1:] == ["--json"]:
        print(json.dumps(state(), indent=2))
        return
    url = "http://127.0.0.1:%d/" % PORT
    show = not os.environ.get("MAC_QUEUE_NO_BROWSER")
    try:
        server = ThreadingHTTPServer(("127.0.0.1", PORT), Handler)
    except OSError:
        print("The dashboard is already open at " + url)
        if show:
            webbrowser.open(url)
        return
    print("The dashboard is at %s\nIt stops by itself 30 minutes after you close the page." % url, flush=True)
    if os.fork():
        if show:
            webbrowser.open(url)
        os._exit(0)
    os.setsid()
    null = os.open(os.devnull, os.O_RDWR)
    for fd in (0, 1, 2):
        os.dup2(null, fd)

    def measure():
        while True:
            loads.append([round(time.time(), 1), round(os.getloadavg()[0], 1)])
            time.sleep(5)
    threading.Thread(target=measure, daemon=True).start()

    def watch():
        while time.monotonic() - last_request < IDLE:
            time.sleep(30)
        os._exit(0)
    threading.Thread(target=watch, daemon=True).start()
    server.serve_forever()


main()
