"""A scratch disk that is the Applications folder of a Mac two people share, without a second
account or a password.

It's a raw HFS+ image mounted with owners honoured, so macOS itself refuses what the other
person's files refuse. We always run as you; between turns the disk is ejected and the owner of
every file changes hands in its catalog (`flip`), so what one person made is the other's to look
at and no more. The other person is `nobody`, an account every Mac has, with a name to show.
"""
import os, struct, subprocess, time

ME = os.getuid()
OTHER = 4294967294  # nobody, "Unprivileged User"
GONE = 502 if ME != 502 else 503  # no such account: someone deleted since


def run(*args, check=True):
    r = subprocess.run(args, capture_output=True, text=True)
    if check and r.returncode:
        raise RuntimeError(f"{args[0]} {args[1] if len(args) > 1 else ''}: {r.stderr.strip()[-300:]}")
    return r.stdout


class Disk:
    def __init__(self, folder, megabytes=600):
        os.makedirs(folder)
        self.image, self.at = f"{folder}/disk.dmg", f"{folder}/disk"
        os.makedirs(self.at)
        run("hdiutil", "create", "-size", f"{megabytes}m", "-fs", "HFS+", "-layout", "NONE", "-volname", "shared", "-type", "UDIF", self.image)
        self.mounted = False
        self.mount()
        self.apps = f"{self.at}/Applications"
        os.mkdir(self.apps)

    def mount(self):
        run("hdiutil", "attach", "-nobrowse", "-noautoopen", "-noverify", "-owners", "on", "-mountpoint", self.at, self.image)
        self.mounted = True

    def eject(self):
        for i in range(20):
            if subprocess.run(["hdiutil", "detach", self.at] + (["-force"] if i > 12 else []), capture_output=True).returncode == 0:
                self.mounted = False
                return
            time.sleep(0.25)
        raise RuntimeError("the disk wouldn't eject")

    def own(self, rule):
        """Ejects, gives each file the owner (and group, mode) `rule(path, uid, mode)` says, mounts again."""
        self.eject()
        changed = 0
        with open(self.image, "r+b") as f:
            f.seek(1024)
            header = f.read(512)
            assert header[:2] == b"H+", "not HFS+"
            block = struct.unpack(">I", header[40:44])[0]
            extents = [struct.unpack(">II", header[288 + i * 8:296 + i * 8]) for i in range(8)]
            size = struct.unpack(">Q", header[272:280])[0]
            catalog = bytearray()
            for start, count in extents:
                f.seek(start * block)
                catalog += f.read(count * block)
            assert len(catalog) >= size, "the catalog is in more pieces than its header lists"
            u16 = lambda at: struct.unpack_from(">H", catalog, at)[0]
            u32 = lambda at: struct.unpack_from(">I", catalog, at)[0]
            node_size, node = u16(32), u32(24)
            records = []
            while node:
                base = node * node_size
                for i in range(u16(base + 10)):
                    at = base + u16(base + node_size - 2 * (i + 1))
                    data = at + 2 + u16(at)
                    if u16(data) in (1, 2):
                        name = catalog[at + 8:at + 8 + 2 * u16(at + 6)].decode("utf-16-be")
                        records.append((u16(data), u32(at + 2), name, u32(data + 8), data + 32))
                node = u32(base)
            folders = {number: (parent, name) for kind, parent, name, number, _ in records if kind == 1}

            def path(parent, name):
                parts = [name]
                while parent > 2:
                    parent, up = folders[parent]
                    parts.append(up)
                return "/".join(reversed(parts))
            for kind, parent, name, number, at in records:
                if parent < 2:
                    continue
                uid, gid, mode = u32(at), u32(at + 4), u16(at + 10)
                new = rule(path(parent, name), uid, mode)
                if new and new != (uid, gid, mode):
                    struct.pack_into(">II", catalog, at, new[0], new[1])
                    struct.pack_into(">H", catalog, at + 10, new[2])
                    changed += 1
            done = 0
            for start, count in extents:
                f.seek(start * block)
                f.write(catalog[done:done + count * block])
                done += count * block
        self.mount()
        return changed

    def like_applications(self, mode=0o775):
        """The folder as macOS has it: the system's, for administrators to change (or, 0755, for nobody else)."""
        self.own(lambda path, uid, m: (0, 80, (m & 0xF000) | mode) if path == "Applications" else None)

    def flip(self, other=OTHER):
        """The other person's turn: yours are theirs, theirs are yours, and names with a user ID in them too."""
        swap = {ME: other, other: ME}
        self.own(lambda path, uid, mode: (swap[uid], 20, mode) if uid in swap and path.startswith("Applications/") else None)
        renames = []
        for name in os.listdir(self.apps):
            for one, two in ((ME, other), (other, ME)):
                for word in ("update", "old"):
                    if f".{word}.{one}" in name:
                        renames.append((name, name.replace(f".{word}.{one}", f".{word}.{two}")))
        for old, new in renames:
            os.rename(f"{self.apps}/{old}", f"{self.apps}/{new}.flip")
        for _, new in renames:
            os.rename(f"{self.apps}/{new}.flip", f"{self.apps}/{new}")

    def give(self, start, to=OTHER):
        """What's at `start` (a path from the disk's root) and in it, someone's."""
        self.own(lambda path, uid, mode: (to, 20, mode) if path == start or path.startswith(start + "/") else None)
