"""Updates on a Mac two people share, tried with the real app (scripts/two-users/run.py --help).

Two people take turns with one copy of the app on a scratch disk (shared_disk.py) where each
one's files are really the other's. A turn is what people do: open it, download an update and
leave, get cut off halfway through one, update, let it update by itself, have the app replaced
underneath. After each turn: the app is there, whole and signed; it's no older than it was; the
person whose app it is got the update they asked for; the other one changed nothing and was told
whose it is; whoever opened it runs what's in place; and their threads are as they were.

Test copies only (`.next`), on scratch data, in the background. Needs a built test copy:
  APP=<folder>/"YourHarness Next.app" scripts/bundle.sh
"""
import argparse, hashlib, json, os, plistlib, random, re, shutil, signal, sqlite3, subprocess, sys, threading, time
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from shared_disk import Disk, GONE, ME, OTHER, run

NAME = "YourHarness Next.app"
LOCK = threading.Lock()


def say(text):
    with LOCK:
        print(text, flush=True)


def free(folder):
    """GB left on the disk it's on."""
    return shutil.disk_usage(folder).free / 1e9


def version(app):
    try:
        with open(f"{app}/Contents/Info.plist", "rb") as f:
            return tuple(int(n) for n in plistlib.load(f)["CFBundleShortVersionString"].split("."))
    except (OSError, ValueError, KeyError, plistlib.InvalidFileException):
        return None


def label(v):
    return ".".join(map(str, v)) if v else "none"


def releases(app, folder, count):
    """The same app as versions 2.0.0, 3.0.0…: the bundles and their disk images."""
    out = {}
    for n in range(2, count + 2):
        v = (n, 0, 0)
        bundle, image = f"{folder}/{n}/{NAME}", f"{folder}/{n}.dmg"
        if not os.path.exists(f"{image}.sha256"):
            os.makedirs(f"{folder}/{n}", exist_ok=True)
            run("cp", "-Rc", app, bundle)
            run("plutil", "-replace", "CFBundleShortVersionString", "-string", label(v), f"{bundle}/Contents/Info.plist")
            run("codesign", "--force", "--sign", "-", "--preserve-metadata=entitlements", bundle)
            run("hdiutil", "create", "-ov", "-volname", f"YourHarness {n}", "-srcfolder", f"{folder}/{n}", "-format", "UDZO", image)
            with open(image, "rb") as f:
                digest = hashlib.sha256(f.read()).hexdigest()
            with open(f"{image}.sha256", "w") as f:
                f.write(f"{digest}  {n}.dmg\n")
        out[v] = (bundle, image)
    return out


class Wrong(Exception):
    pass


class Walk:
    """One shared Mac: its disk, both people's data, the newest release out."""

    def __init__(self, name, out, app, versions, seed_data, tools):
        self.name, self.dir, self.versions, self.tools = name, f"{out}/{name}", versions, tools
        os.makedirs(self.dir)
        self.disk = Disk(f"{self.dir}/mac")
        self.app = f"{self.disk.apps}/{NAME}"
        run("ditto", app, self.app)
        self.disk.like_applications()
        self.turn, self.who, self.wrong, self.delay = 0, "Ann", [], None
        self.released = (1, 0, 0)
        self.seen = set()
        self.may, self.stays = None, False  # who may update, when it isn't just the owner; whether some of the old copy can't go
        self.data = {}
        for person in ("Ann", "Ben"):
            d = f"{self.dir}/{person}"
            os.makedirs(f"{d}/home")
            os.makedirs(f"{d}/tmp")
            for f in ("harness.sqlite", "harness.sqlite-wal"):
                if os.path.exists(f"{seed_data}/{f}"):
                    run("cp", "-c", f"{seed_data}/{f}", f"{d}/{f}")
            self.data[person] = d
        self.threads = {p: self.fingerprint(p) for p in self.data}

    # What's there

    def fingerprint(self, person):
        """Their threads and messages, in one number."""
        db = sqlite3.connect(f"{self.data[person]}/harness.sqlite")
        try:
            h = hashlib.sha256()
            for table in ("projects", "entries", "transcripts"):
                for row in db.execute(f"select * from {table} order by 1, 2"):
                    h.update(repr(row).encode())
            for row in db.execute("select id from threads order by 1"):
                h.update(row[0].encode())
            return h.hexdigest()[:12]
        finally:
            db.close()

    def ran(self, person):
        db = sqlite3.connect(f"file:{self.data[person]}/harness.sqlite?mode=ro", uri=True, timeout=5)
        try:
            row = db.execute("select value from settings where key='lastRunVersion'").fetchone()
            return tuple(int(n) for n in json.loads(row[0]).split(".")) if row else None
        except sqlite3.OperationalError:
            return None
        finally:
            db.close()

    def owner(self, path=None):
        uid = os.lstat(path or self.app).st_uid
        return "me" if uid == ME else "them"

    def beside(self):
        """What lies next to the app: name → whose."""
        return {n: self.owner(f"{self.disk.apps}/{n}") for n in os.listdir(self.disk.apps) if n.startswith(f".{NAME}.")}

    def processes(self):
        out = []
        for line in run("ps", "-axww", "-o", "pid=,ppid=,args=").splitlines():
            pid, parent, args = line.split(None, 2)
            if self.disk.at in args or self.dir in args:
                out.append((int(pid), int(parent), args))
        return out

    def copies(self):
        """The app's own processes on this disk (this test's, nobody else's)."""
        now = [pid for pid, _, args in self.processes() if args.startswith(f"{self.disk.apps}/") and "/Contents/MacOS/YourHarness" in args]
        self.seen.update(now)
        return now

    def real_agents(self):
        """Agents' CLIs these copies started that aren't the stand-ins."""
        ours = set(self.copies())
        return [args[:120] for pid, parent, args in ((int(l.split(None, 2)[0]), int(l.split(None, 2)[1]), l.split(None, 2)[2]) for l in run("ps", "-axww", "-o", "pid=,ppid=,args=").splitlines())
                if parent in ours and re.search(r"antigravity|/agy |/claude ", args) and self.tools not in args]

    def jobs(self):
        """What the updater of any copy seen here still has with launchd."""
        labels = [l.split("\t")[-1] for l in run("launchctl", "list").splitlines()]
        return [l for l in labels if re.search(r"\.yourharness\.update\.\d+$", l) and int(l.rsplit(".", 1)[1]) in self.seen]

    # What people do

    def open(self, **env):
        d = self.data[self.who]
        self.log = f"{self.dir}/{self.turn:02}-{self.who}.log"
        with open(f"{self.dir}/release.json", "w") as f:
            if self.released in self.versions:
                image = self.versions[self.released][1]
                assets = [{"name": "a.dmg", "browser_download_url": f"file://{image}", "size": os.path.getsize(image)}, {"name": "a.dmg.sha256", "browser_download_url": f"file://{image}.sha256"}]
            else:
                assets = [{"name": "a.dmg", "browser_download_url": "file:///nowhere", "size": 1}]
            json.dump({"tag_name": f"v{label(self.released)}", "name": "", "body": "- A made-up release.", "assets": assets}, f)
        settings = dict(YH_BACKGROUND=1, YH_BOTS=0, YH_AUTOMATIONS=0, YH_CLI=0, YH_NOTIFICATIONS="log", YH_STALLS=0, YH_DATA_DIR=d, HOME=f"{d}/home", TMPDIR=f"{d}/tmp",
                        YH_PATH=f"{self.tools}:/usr/bin:/bin:/usr/sbin:/sbin", YH_UPDATE_FEED=f"{self.dir}/release.json", YH_QUIT_ANSWER="quit", YH_QUIT_AFTER=200, **env)
        args = ["open", "-g", "-n", "--stderr", self.log]
        for k, v in settings.items():
            args += ["--env", f"{k}={v}"]
        # macOS may refuse one it still knows from before the disk was mounted again: said, then tried again.
        for left in (2, 1, 0):
            try:
                return run(*args, self.app)
            except RuntimeError as e:
                there = os.path.exists(f"{self.app}/Contents/MacOS/YourHarness")
                say(f"{self.name:>10}    macOS wouldn't open it (the program is {'there' if there else 'MISSING'}): {e}")
                if not left or not there:
                    raise
                time.sleep(1)

    def said(self):
        try:
            with open(self.log, errors="replace") as f:
                return [l[7:].strip() for l in f if l.startswith("UPDATE ") and not l.startswith("UPDATE downloading")]
        except OSError:
            return []

    def until(self, what, seconds):
        end = time.time() + seconds
        while time.time() < end:
            got = what()
            if got:
                return got
            time.sleep(0.15)
        return None

    def heard(self, pattern, seconds):
        return self.until(lambda: next((l for l in self.said() if re.match(pattern, l)), None), seconds)

    def close(self, crash=False):
        """Quits every copy (or cuts it off with all it started, as the power going does)."""
        if crash:
            children = {pid: parent for pid, parent, _ in ((int(a), int(b), 0) for a, b in (l.split() for l in run("ps", "-axo", "pid=,ppid=").splitlines()))}
            for copy in self.copies():
                family = [copy]
                for pid in family:
                    family += [c for c, parent in children.items() if parent == pid]
                for pid in reversed(family):
                    try:
                        os.kill(pid, signal.SIGKILL)
                    except ProcessLookupError:
                        pass
        else:
            for pid in self.copies():
                os.kill(pid, signal.SIGTERM)
        if not self.until(lambda: not self.processes(), 15):
            for pid, _, _ in self.processes():
                try:
                    os.kill(pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
            self.until(lambda: not self.processes(), 5)
        # A cut-off update leaves its disk image mounted; a power cut wouldn't.
        for line in run("mount").splitlines():
            m = re.match(r"/dev/\S+ on (.*/YourHarness-update-.*/mount) \(", line)
            if m and self.dir in m.group(1):
                subprocess.run(["hdiutil", "detach", "-force", m.group(1)], capture_output=True)

    def restarted(self, first, seconds=25):
        """The copy that updated is gone, and another runs."""
        return self.until(lambda: (lambda now: now and first not in now)(self.copies()), seconds)

    def go(self, action):
        if free(self.dir) < 3:
            raise RuntimeError("less than 3 GB free on this Mac")
        self.turn += 1
        before, whose, left = version(self.app), self.owner(), self.beside()
        newer = self.released > before
        may = whose == "me" if self.may is None else self.may
        if action == "replaced" and not (newer and not may):
            action = "auto"
        got = getattr(self, action)()
        said = self.said()
        real = self.real_agents()
        self.close(crash=got == "crash")
        if real:
            raise RuntimeError(f"a real agent CLI was started, which may ask to sign in: {real}")
        after = version(self.app)
        note = []
        check = lambda ok, text: None if ok else note.append(text)
        # Whatever happened:
        signed = subprocess.run(["codesign", "--verify", "--deep", "--strict", self.app], capture_output=True).returncode == 0
        check(after is not None, "THE APP IS GONE")
        check(signed, "THE APP IS BROKEN")
        check(after is None or after >= before, "went back to an older version")
        check(self.fingerprint(self.who) == self.threads[self.who], "THREADS CHANGED")
        check(self.until(lambda: not self.jobs(), 5), f"still with launchd: {self.jobs()}")
        # What was asked for:
        if action in ("update", "auto") and newer:
            if may:
                check(after == self.released, f"asked for {label(self.released)} and still on {label(after)}: {(said or ['said nothing'])[-1][:110]}")
            else:
                check(after == before and self.owner() == whose, "changed someone else's app")
        if action == "replaced":
            check(after == self.released, "the replacement didn't stay")
        if got not in ("crash",) and action != "download":
            check(self.ran(self.who) == after, f"runs {label(self.ran(self.who))}, not the {label(after)} in place")
        if not may and newer:
            check(any(l.startswith("held:") for l in said) or action == "look", "wasn't told whose app it is")
            check(not [n for n, o in self.beside().items() if o == "me"], "left files next to someone else's app")
        # Their own leftovers go when they open it (what's cut off waits for the next time).
        if got != "crash" and not self.stays and any(o == "me" and not re.search(r"\.update\.\d+$", n) for n, o in self.beside().items()):
            note.append(f"left behind: {[n for n, o in self.beside().items() if o == 'me']}")
        self.wrong += [f"turn {self.turn}: {n}" for n in note]
        them = "their own app" if may else "the other's app"
        say(f"{self.name:>10} {self.turn:2} {self.who} {action:<9}{'(cut off) ' if got == 'crash' else '':<10} {them:<15} out {label(self.released)}  {label(before)} → {label(after)}  {'ok' if not note else 'WRONG: ' + '; '.join(note)}")
        return note

    def look(self):
        self.open()
        self.heard(r"available|UpToDate|ready|waiting|replacing|failed|held", 6)
        time.sleep(0.8)

    def download(self):
        self.open(YH_UPDATE_DOWNLOAD=1)
        self.heard(r"ready|UpToDate|failed|held", 90)
        time.sleep(0.5)

    def halfway(self):
        """Cut off while the new version is being copied and checked."""
        self.open(YH_UPDATE_DOWNLOAD=1)
        if self.delay == "power":
            return self.half_there()
        if self.heard(r"preparing|UpToDate|failed|held", 20) and any(l.startswith("preparing") for l in self.said()):
            time.sleep(self.delay if self.delay is not None else self.chance.uniform(0, 1.6))
        return "crash"

    def half_there(self):
        """What the power going can leave: every file is listed, not all of what's in them reached
        the disk. (Killing the app alone can't: the file that says the version is copied last.)"""
        app = self.until(self.copies, 8)
        copies = [f"{self.disk.apps}/.{NAME}.update{end}" for end in ("", f".{ME}")]
        end = time.time() + 25
        while time.time() < end and not any(version(c) for c in copies):
            time.sleep(0.001)
        # The app first, so it can't tidy up after its copying stops.
        os.kill(app[0], signal.SIGKILL)
        subprocess.run(["pkill", "-KILL", "-f", f"^/usr/bin/ditto .*{re.escape(self.disk.apps)}/"])
        for copy in filter(version, copies):
            os.truncate(f"{copy}/Contents/MacOS/YourHarness", 1 << 20)
        return "crash"

    def waiting(self):
        """An update downloaded before, that only needs Restart (up to 1.0.7 under one name for everyone)."""
        found = [version(f"{self.disk.apps}/.{NAME}.update{end}") for end in ("", f".{ME}")]
        return any(v and v > version(self.app) for v in found)

    def update(self):
        # Restart is there already: pressed by the automatic restart, which does the same.
        if self.waiting():
            return self.auto()
        self.open(YH_UPDATE_DOWNLOAD=1, YH_UPDATE_RESTART=1)
        first = self.until(self.copies, 8)
        if self.heard(r"ready|UpToDate|failed|held", 90) and any(l.startswith("ready") for l in self.said()):
            self.restarted(first[0])
            self.until(lambda: self.ran(self.who) == version(self.app), 6)

    def auto(self):
        self.open(YH_AUTO_UPDATE=1, YH_UPDATE_IDLE=1, YH_UPDATE_COUNTDOWN=1)
        first = self.until(self.copies, 8)
        self.heard(r"ready|waiting|UpToDate|failed|held", 90)
        if any(re.match("ready|waiting", l) for l in self.said()):
            self.restarted(first[0])
            self.until(lambda: self.ran(self.who) == version(self.app), 6)

    def replaced(self):
        """The other person updates the app while this one's copy runs."""
        run("ditto", self.versions[self.released][0], f"{self.disk.apps}/.placed")
        self.disk.give("Applications/.placed")
        self.open(YH_AUTO_UPDATE=1, YH_UPDATE_IDLE=1, YH_UPDATE_COUNTDOWN=1, YH_UPDATE_LOOK=1)
        first = self.until(self.copies, 8)
        self.heard(r"held", 10)
        os.rename(self.app, f"{self.disk.apps}/.gone")
        os.rename(f"{self.disk.apps}/.placed", self.app)
        self.restarted(first[0])
        self.until(lambda: self.ran(self.who) == version(self.app), 6)

    # What happens to the Mac

    def switch(self):
        self.sweep()
        self.disk.flip()
        self.who = "Ben" if self.who == "Ann" else "Ann"

    def sweep(self):
        gone = f"{self.disk.apps}/.gone"
        if os.path.exists(gone):
            self.disk.give("Applications/.gone", ME)
            shutil.rmtree(gone)

    def in_finder(self, bundle):
        """This person replaces the app by hand, an administrator's password given."""
        if self.owner() == "me":
            shutil.rmtree(self.app)
        else:
            os.rename(self.app, f"{self.disk.apps}/.gone")
        run("ditto", bundle, self.app)
        self.sweep()

    def end(self):
        self.close()
        for person in self.data:
            if self.fingerprint(person) != self.threads[person]:
                self.wrong.append(f"{person}'s threads changed")
        self.disk.eject()
        # The disk and both people's data are about 1.5 GB; the logs stay.
        os.remove(self.disk.image)
        for d in self.data.values():
            shutil.rmtree(d)


def stand_ins(tools):
    """For the agents' CLIs, found before the real ones: `agy` with these empty homes would open a
    sign-in page in the browser."""
    os.makedirs(tools)
    for name in ("claude", "agy"):
        with open(f"{tools}/{name}", "w") as f:
            f.write("#!/bin/sh\nexit 1\n")
        os.chmod(f"{tools}/{name}", 0o755)
    return tools


def newest(walk, chance):
    later = [v for v in sorted(walk.versions) if v > walk.released]
    if later and chance > 0:
        walk.released = later[0]


def wander(walk, turns, seed):
    """Two people, any order, a new release now and then."""
    walk.chance = random.Random(seed)
    for _ in range(turns):
        if walk.chance.random() < 0.5:
            walk.switch()
        # Always something to get when everyone's current; sometimes two releases go by.
        if walk.released <= version(walk.app) or walk.chance.random() < 0.15:
            newest(walk, 1)
        walk.go(walk.chance.choices(["update", "auto", "download", "halfway", "look", "replaced"], [4, 3, 3, 3, 1, 2])[0])


def cut_off(walk, delays):
    """Cut off at each moment of the copying, then opened again and left to update. The power
    going comes first: a copy that has its version already and lacks the rest."""
    first, second = sorted(walk.versions)[:2]
    for walk.delay in delays:
        walk.released = first
        if version(walk.app) != first:
            walk.in_finder(walk.versions[first][0])
        walk.released = second
        walk.go("halfway")
        for name in walk.beside():
            path = f"{walk.disk.apps}/{name}"
            whole = subprocess.run(["codesign", "--verify", "--deep", "--strict", path], capture_output=True).returncode == 0
            say(f"{walk.name:>10}    cut off {'by the power' if walk.delay == 'power' else f'{walk.delay:.2f} s in'}: {name} is {label(version(path))}, {'whole' if whole else 'NOT WHOLE'}")
        walk.go("auto")


def upgrade(walk, older, times):
    """The step everyone takes once: the older copy, by its own updater, to the new one; which then
    has to be able to update itself."""
    first, second = sorted(walk.versions)[:2]
    for n in range(times):
        if n:
            walk.in_finder(older)
        walk.released = first
        walk.go(("update", "auto")[n % 2])
        walk.released = second
        walk.go(("auto", "update")[n % 2])


def odd(walk):
    """Owners an app has on some Macs besides one of the two people."""
    first, second = sorted(walk.versions)[:2]
    app = f"Applications/{NAME}"
    whole = lambda who: lambda path, uid, mode: (who, 20, mode) if path == app or path.startswith(app + "/") else None
    program = f"{app}/Contents/MacOS"
    inside = lambda outer, inner: lambda path, uid, mode: (inner if path.startswith(program) else outer, 20, mode) if path == app or path.startswith(app + "/") else None
    for what, rule, may, stays in [
        ("an account deleted since", whole(GONE), True, False),
        ("the system", whole(0), True, False),
        ("this person, the program in it the other's", inside(ME, OTHER), True, True),
        ("the other person, the program in it this one's", inside(OTHER, ME), False, False),
        ("this person, in a folder only an administrator can change", whole(ME), False, False),
    ]:
        # A fresh copy each time, nothing next to it.
        walk.disk.own(lambda path, uid, mode: (ME, 20, mode) if path.startswith("Applications/") else None)
        for name in os.listdir(walk.disk.apps):
            shutil.rmtree(f"{walk.disk.apps}/{name}")
        run("ditto", walk.versions[first][0], walk.app)
        walk.disk.own(rule)
        walk.disk.like_applications(0o755 if "administrator" in what else 0o775)
        walk.released, walk.may, walk.stays = second, may, stays
        say(f"{walk.name:>10}    the app belongs to {what}: {'updates' if may else 'is left alone'}")
        walk.go("auto")
        walk.go("look")
    walk.disk.like_applications()
    walk.disk.own(lambda path, uid, mode: (ME, 20, mode) if path.startswith("Applications/") else None)


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("app", help="the built test copy")
    p.add_argument("out", help="a new folder for this run (1.5 GB a walk while it runs; logs after)")
    p.add_argument("--data", required=True, help="a folder with a harness.sqlite to clone for each person")
    p.add_argument("--versions", help="where the made-up releases are kept between runs")
    p.add_argument("--stuck", metavar="APP", help="an older test copy that locks up: start each walk from the mess it makes, then replace it in Finder")
    p.add_argument("--upgrade-from", metavar="APP", help="instead of wandering: an older test copy updates itself to the new one, which then updates again, --turns times")
    p.add_argument("--cut-off", action="store_true", help="instead of wandering: the power goes, then the app is cut off at 32 moments of an update's copying, each opened again after")
    p.add_argument("--power", action="store_true", help="the power going only")
    p.add_argument("--odd", action="store_true", help="instead of wandering: an app that belongs to a deleted account, to the system, to both people at once, or lies in a folder only an administrator can change")
    p.add_argument("--walks", type=int, default=4)
    p.add_argument("--turns", type=int, default=10)
    p.add_argument("--seed", type=int, default=1)
    a = p.parse_args()
    out = os.path.abspath(a.out)
    os.makedirs(out)
    needs = 4 + 1.5 * a.walks + (0 if a.versions and os.path.exists(a.versions) else 1.5)
    if free(out) < needs:
        sys.exit(f"{a.walks} shared Macs need {needs:.0f} GB free and there are {free(out):.0f}: fewer --walks, or make room.")
    tools = stand_ins(f"{out}/tools")
    versions = releases(os.path.abspath(a.app), os.path.abspath(a.versions or f"{out}/versions"), 8)
    old = releases(os.path.abspath(a.stuck), os.path.abspath(f"{a.versions or out + '/versions'}-stuck"), 2) if a.stuck else {}
    walks, threads = [], []

    def one(i):
        walk = Walk(f"walk-{i + 1}", out, os.path.abspath(a.stuck or a.upgrade_from or a.app), old or versions, os.path.abspath(a.data), tools)
        walks.append(walk)
        try:
            if a.stuck:
                walk.chance = random.Random(a.seed + i)
                walk.go("look")
                # Its two ways to lock up: the other's download in the way, or the other's old copy.
                walk.released = (2, 0, 0)
                walk.switch(); walk.go("update" if i % 2 else "download")
                walk.released = (3, 0, 0)
                if not i % 2:
                    walk.switch()
                walk.go("update")
                mess = version(walk.app) != (3, 0, 0)
                walk.wrong = [] if mess else ["the older copy didn't lock up: this walk proves nothing about getting out of it"]
                walk.versions, walk.released = versions, (4, 0, 0)
                walk.in_finder(versions[(4, 0, 0)][0])
                say(f"{walk.name:>10}    {walk.who} replaces the app in Finder with 4.0.0; lying next to it: {walk.beside()}")
            if a.upgrade_from:
                upgrade(walk, os.path.abspath(a.upgrade_from), a.turns)
            elif a.odd:
                odd(walk)
            elif a.power:
                cut_off(walk, ["power"] * 3)
            elif a.cut_off:
                cut_off(walk, ["power"] * 3 + [n * 0.06 for n in range(32)][i::a.walks])
            else:
                wander(walk, a.turns, a.seed + i)
        except Exception as e:
            walk.wrong.append(f"the test itself stopped: {type(e).__name__}: {e}")
        try:
            walk.end()
        except Exception as e:
            walk.wrong.append(f"the test itself couldn't finish: {e}")
    for i in range(a.walks):
        t = threading.Thread(target=one, args=(i,))
        t.start()
        threads.append(t)
        time.sleep(1.5)
    for t in threads:
        t.join()
    wrong = [f"{w.name} {n}" for w in walks for n in w.wrong]
    print(f"\n{sum(w.turn for w in walks)} turns on {len(walks)} shared Macs, {len(wrong)} wrong")
    for w in wrong:
        print("  " + w)
    sys.exit(1 if wrong else 0)


if __name__ == "__main__":
    main()
