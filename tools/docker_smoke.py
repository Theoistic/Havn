"""Exercises Havn on a real container engine.

    python tools/docker_smoke.py --start target/debug/havn

starts that server for the check, on free ports of this machine and with a
data directory of its own, and stops it afterwards. What was made for a part
that passed is removed again; what is left of one that failed stays, to be
looked at. The server's own warnings and errors fail the check too. At the
end the server is killed in the middle of a deploy and has to go on with it
(crash), and its backups go to an S3 server in a container and come back from
there (elsewhere).

To try a server that runs already, with --proxy (and --storage for the
storage part), set HAVN_TOKEN to its bootstrap token and run

    python tools/docker_smoke.py --api-port 7080 --proxy-port 80

The parts run side by side, each on an app of its own. Name some to run only
those: `... deploys mysql`. Four run only when named. The certificates part
needs a server whose --acme-directory proves names it is told of, such as
Let's Encrypt's test server Pebble. The scan part fetches the image scanner
and its list of known holes, about 1.8 GB, and has every image scanned
meanwhile. The marketplace part installs what the marketplace offers, three
at a time, and deletes the images again; `--only ghost,n8n` tries some. The
cleaning part has Havn clean up the disk by itself, which also empties the
build cache of this computer's Docker, and needs a disk that is half full.
"""
import argparse
import base64
import concurrent.futures
import contextlib
import datetime
import hashlib
import hmac
import itertools
import json
import os
import re
import secrets
import shutil
import socket
import ssl
import subprocess
import sys
import tempfile
import threading
import time
import traceback
import urllib.error
import urllib.request

requests = itertools.count(secrets.randbits(40))
http = urllib.request.build_opener(urllib.request.ProxyHandler({}))
started = time.monotonic()


def say(part, text):
    print(f"[{time.monotonic() - started:4.0f} s] {part}: {text}", flush=True)


def api(command=None):
    body = None
    if command:
        body = json.dumps({"id": next(requests), "command": command}).encode()
    path = "commands" if command else "snapshot"
    request = urllib.request.Request(
        f"http://127.0.0.1:{args.api_port}/api/ui/v1/{path}", body,
        {"Authorization": "Bearer " + os.environ["HAVN_TOKEN"], "Content-Type": "application/json"},
    )
    with http.open(request, timeout=30) as response:
        result = json.load(response)
    if command:
        if "Err" in result["outcome"]:
            raise RuntimeError(result["outcome"]["Err"]["message"])
        return result["outcome"]["Ok"]
    snapshot = result["snapshot"]
    if snapshot["capabilities"]["save_failed"]:
        raise RuntimeError("The server reported an unsaved change")
    return snapshot


def send(area, action, **fields):
    return api({area: {action: fields} if fields else action})


def docker(*arguments):
    return subprocess.run(["docker", *arguments], capture_output=True, text=True, check=True).stdout.strip()


class Part:
    """One thing tried, on an app of its own."""

    def __init__(self, what):
        self.what = what
        self.app = f"{what}-{secrets.token_hex(3)}"
        snapshot = api()
        self.node = snapshot["cluster"]["nodes"][0]["name"]
        self.host = f"{self.app}.{snapshot['system']['installation']['suffix']}"

    def wait_for(self, label, read, seconds=300):
        deadline = time.monotonic() + seconds
        while time.monotonic() < deadline:
            result = read(api())
            if result:
                say(self.what, label)
                return result
            time.sleep(1)
        raise TimeoutError(f"{label}, after {seconds} s")

    def tidy(self):
        """Removes what was made: the app, its databases, its bucket."""
        if any(a["name"] == self.app for a in api()["apps"]):
            send("Apps", "Delete", app=self.app)
        self.wait_for("the app is gone", lambda s: all(a["name"] != self.app for a in s["apps"]))
        for database in api()["databases"]["list"]:
            if database["name"].startswith(self.app):
                send("Databases", "Delete", name=database["name"], apps_may_break=True)
        self.wait_for("its databases are gone", lambda s: not [
            d for d in s["databases"]["list"] if d["name"].startswith(self.app)])
        if any(b["name"] == self.app for b in api()["storage"]["buckets"]):
            self.wait_for("its bucket is free", lambda s: not self.bucket(s)["apps"])
            send("Storage", "EmptyBucket", name=self.app)
            self.wait_for("its bucket is empty", lambda s: not self.bucket(s)["objects"])
            send("Storage", "DeleteBucket", name=self.app)
        if shutil.which("docker"):
            self.wait_for("nothing is left in Docker", lambda _: not self.in_docker(), 60)
            for image in self.builds():
                docker("rmi", image)

    def bucket(self, snapshot):
        return next(b for b in snapshot["storage"]["buckets"] if b["name"] == self.app)

    def in_docker(self):
        """The containers, networks and volumes that were made for it."""
        names = "{{.Name}}"
        return "".join(
            docker(*what, "--filter", f"name={self.app}", "--format", form)
            for what, form in [(["ps", "-a"], "{{.Names}}"), (["network", "ls"], names), (["volume", "ls"], names)])

    def builds(self):
        """The images Havn built for it."""
        listed = docker("images", "--format", "{{.Repository}}:{{.Tag}}").splitlines()
        return [name for name in listed if f"/{self.app}:" in name]

    def create(self, path="/"):
        send("Apps", "Create", name=self.app)
        send("Config", "SetHealth", app=self.app,
             health=dict(path=path, interval=2, timeout=1, failures=3, grace=2))

    def deploy(self, image, version, failure=None):
        send("Deploys", "Start", app=self.app, source="image " + image)
        return self.rollout(version, failure)

    def rollout(self, version, failure=None):
        """Waits for a release, or for its deploy to fail with `failure` as the reason."""
        def read(snapshot):
            app = self.mine(snapshot)
            deploy = next((d for d in snapshot["deploys"]
                           if d["app"] == self.app and d["release"] == version), None)
            if not deploy:
                return None
            state = deploy["state"]
            if isinstance(state, dict) and "Failed" in state:
                reason = state["Failed"]["reason"]
                if failure and failure in reason and app["live"] == version - 1:
                    return True
                raise RuntimeError(reason + "\n" + "\n".join(l["text"] for l in deploy["log"][-15:]))
            if state == "Succeeded":
                if failure or app["live"] != version:
                    raise RuntimeError("Unexpected live release")
                return next(r["image"] for r in app["releases"] if r["version"] == version)
        return self.wait_for(f"release {version}" + (" was held back" if failure else ""), read, 600)

    def log(self, version):
        """What the deploy of a release said, line by line."""
        deploys = api()["deploys"]
        deploy = next(d for d in deploys if d["app"] == self.app and d["release"] == version)
        return [line["text"] for line in deploy["log"]]

    def mine(self, snapshot):
        return next(a for a in snapshot["apps"] if a["name"] == self.app)

    def answers(self, expected, host=None, path="/", headers=None):
        request = urllib.request.Request(
            f"http://127.0.0.1:{args.proxy_port}{path}", headers={"Host": host or self.host, **(headers or {})})
        with http.open(request, timeout=10) as response:
            body = response.read()
            if response.status != 200 or expected not in body:
                raise RuntimeError(f"Unexpected response from the proxy: {body[:200]}")
            return body

    def database(self, snapshot, name):
        return next((d for d in snapshot["databases"]["list"] if d["name"] == name), None)

    def finished(self, name):
        def read(snapshot):
            row = self.database(snapshot, name)
            if row and not row["operation"] and row["finished"]:
                if not row["finished"]["ok"]:
                    raise RuntimeError(row["finished"]["text"])
                return row
        return read

    def back_up(self, name):
        before = {b["id"] for b in self.database(api(), name)["backups"]}
        send("Databases", "Backup", name=name)
        backup = self.wait_for("backed up", lambda s: next(
            (b for b in self.database(s, name)["backups"]
             if b["id"] not in before and b["state"] == "Done"), None))
        self.wait_for("backup finished", self.finished(name))
        return backup

    def query(self, name, sql, write=False):
        send("Databases", "Query", name=name, sql=sql, write=write)

        def answer(snapshot):
            result = self.database(snapshot, name)["console"]
            if result and result["sql"] == sql and result["answer"]:
                if "Error" in result["answer"]:
                    raise RuntimeError(result["answer"]["Error"])
                return result["answer"]
        return self.wait_for("answered: " + sql[:40], answer)

    def run(self, command, expected):
        """Runs a one-off command in the app and returns what it printed."""
        send("Work", "RunCommand", app=self.app, command=command)

        def read(snapshot):
            for one in snapshot["work"]["commands"]:
                if one["app"] == self.app and one["command"] == command and one["state"] != "Running":
                    text = "\n".join(line["text"] for line in one["output"])
                    if one["state"] != "Succeeded" or expected not in text:
                        raise RuntimeError(f"{command}: {one['state']}\n{text}")
                    return text
        return self.wait_for("ran: " + command[:50], read)


def deploys(part):
    """A deploy, one that must be held back, a rollback, stop and start."""
    part.create()
    first = part.deploy("nginx:alpine", 1)
    part.answers(b"Welcome to nginx")
    if "@sha256:" not in first:
        raise RuntimeError("Missing repository digest")
    part.deploy("httpd:alpine", 2)
    part.answers(b"It works!")
    part.deploy("traefik:v3.3", 3, failure="health check")
    part.answers(b"It works!")
    send("Apps", "Rollback", app=part.app, to=1)
    if part.rollout(4) != first:
        raise RuntimeError("Rollback changed the image")
    part.answers(b"Welcome to nginx")
    part.run("echo printed-$((40+2))", "printed-42")
    send("Apps", "Stop", app=part.app)
    part.wait_for("stopped", lambda s: not [
        c for c in s["cluster"]["containers"] if c["app"] == part.app])
    send("Apps", "Start", app=part.app)
    part.wait_for("started again", lambda s: s["capabilities"]["proxy_targets"].get(part.app) == 1)
    part.answers(b"Welcome to nginx")


def processes(part):
    """What an app runs beside its web process, and what outlives its containers."""
    part.create()
    part.deploy("nginx:alpine", 1)
    send("Config", "AddVolume", app=part.app, process="web", mount="/data", size_gib=1)
    # Its first container puts something in the volume, and all of them show it.
    send("Config", "SetCommand", app=part.app, process="web", command=(
        "test -s /data/born || cat /proc/sys/kernel/random/uuid > /data/born; "
        "cp /data/born /usr/share/nginx/html/born.txt; exec nginx -g 'daemon off;'"))
    part.rollout(2)
    born = part.answers(b"-", path="/born.txt")

    send("Config", "SetReleaseCommand", app=part.app, command="sleep 3; echo moved-$((40+2)); hostname")
    part.deploy("nginx:stable-alpine", 3)
    if part.answers(b"-", path="/born.txt") != born:
        raise RuntimeError("The volume did not outlive its container")
    log = "\n".join(part.log(3))
    if not 0 < log.find("moved-42") < log.find(f"Starting {part.app}-web-r3"):
        raise RuntimeError("The release command did not run before the release:\n" + log)
    send("Config", "SetReleaseCommand", app=part.app, command="echo it will not; exit 3")
    part.deploy("nginx:alpine", 4, failure="The release command failed. It exited with 3")
    part.answers(b"Welcome to nginx")
    send("Config", "SetReleaseCommand", app=part.app, command="")

    send("Config", "AddProcess", app=part.app, process="worker", command="while true; do date; sleep 1; done")
    part.rollout(5)
    part.wait_for("the worker runs beside it", lambda s: [
        (c["process"], c["state"]) for c in sorted(s["cluster"]["containers"], key=lambda c: c["process"])
        if c["app"] == part.app] == [("web", "Running"), ("worker", "Running")])
    send("Config", "SetCommand", app=part.app, process="worker", command="sleep 1; exit 1")
    part.rollout(6, failure="worker")
    if part.answers(b"-", path="/born.txt") != born:
        raise RuntimeError("The volume is not what it was")


def locked(part):
    """A program that locks its files, which cannot run beside the one before."""
    part.create()
    part.deploy("nginx:alpine", 1)
    send("Config", "AddVolume", app=part.app, process="web", mount="/data", size_gib=1)
    send("Config", "SetCommand", app=part.app, process="web", command=(
        "exec 9>/data/lock; flock -n 9 || exit 75; exec nginx -g 'daemon off;'"))
    part.rollout(2)
    part.deploy("nginx:stable-alpine", 3, failure="exited with code 75")
    send("Config", "SetStopFirst", app=part.app, on=True)
    part.deploy("nginx:stable-alpine", 4)
    part.answers(b"Welcome to nginx")
    # This image has no nginx, so the release before has to come back.
    part.deploy("httpd:alpine", 5, failure="exited with code 127")

    def back(snapshot):
        with contextlib.suppress(RuntimeError, OSError):
            return part.answers(b"Welcome to nginx")
    part.wait_for("the old release serves again", back, 60)
    if "v4 starts again." not in part.log(5):
        raise RuntimeError("The log does not say that v4 starts again")


def upgrade(part, db, to):
    """An upgrade to a version that needs new files, checked first."""
    send("Databases", "Precheck", name=db, to=to)
    check = part.wait_for("upgrade checked", lambda s: part.database(s, db)["precheck"], 600)
    if check["problems"]:
        raise RuntimeError(f"The upgrade to {to} cannot be: {check['problems']}")
    send("Databases", "Upgrade", name=db, to=to)
    row = part.wait_for("upgraded", part.finished(db), 600)
    if row["version"] != to:
        raise RuntimeError(f"It runs {row['version']} after the upgrade to {to}")


def restored_over(part, db, backup):
    send("Databases", "Restore", name=db, to=backup["at"], backup=backup["id"], over_live=True)
    part.wait_for("restored over the live data", part.finished(db))
    rows = part.query(db, "SELECT value AS back FROM havn_smoke")["Rows"]["rows"]
    if rows != [["42"]]:
        raise RuntimeError(f"The data restored in place does not match: {rows}")


def sql_database(part, kind, version, newer, port, setting, more=((), "SELECT 1", "1")):
    """A linked SQL database: reached by the app, backed up, restored, upgraded.

    setting: a statement that sets something, a question for it, and the answer
    that must still be given after the upgrade.
    more: the same with several statements, for what a restore must bring back.
    """
    part.create()
    part.deploy("nginx:alpine", 1)
    db = part.app + "-db"
    send("Databases", "Create", name=db, kind=kind, version=version, node=part.node,
         memory_mib=768, disk_gib=2, nightly=True, link=part.app)
    part.wait_for("database made and linked", part.finished(db))
    part.rollout(2)
    part.run(f"nc -zw 3 {db}.db.havn.internal {port} && echo reached", "reached")
    part.run("test -n \"$DATABASE_URL\" && echo has-url", "has-url")
    part.query(db, "CREATE TABLE havn_smoke AS SELECT 42 AS value", True)
    statements, ask_more, brought_back = more
    for statement in statements:
        part.query(db, statement, True)
    part.query(db, "ALTER TABLE havn_smoke ADD PRIMARY KEY (value)", True)
    backup = part.back_up(db)
    # Several at once: the last one answers.
    changed = part.query(db, "SELECT 1 AS one; UPDATE havn_smoke SET value = 7", True)
    if changed != {"Changed": {"rows": 1}}:
        raise RuntimeError(f"Not the answer of the last statement: {changed}")
    # A restore must not leave it, nor may what it refers to stand in the way.
    part.query(db, "CREATE TABLE made_later (one INT, FOREIGN KEY (one) REFERENCES havn_smoke (value))", True)
    send("Databases", "Restore", name=db, to=backup["at"], backup=backup["id"], over_live=False)
    copy = db + "-restored"
    part.wait_for("restored to a copy", part.finished(copy))
    rows = part.query(copy, "SELECT value FROM havn_smoke")["Rows"]["rows"]
    if rows != [["42"]]:
        raise RuntimeError(f"The restored data does not match: {rows}")
    rows = part.query(copy, ask_more)["Rows"]["rows"]
    if rows != [[brought_back]]:
        raise RuntimeError(f"The copy lacks more than data: {rows}")
    send("Databases", "Dismiss", name=db)
    restored_over(part, db, backup)
    rows = part.query(db, "SELECT count(*) FROM information_schema.tables WHERE table_name = 'made_later'")["Rows"]["rows"]
    if rows != [["0"]]:
        raise RuntimeError("A table made since the backup outlived the restore")
    change, ask, set_to = setting
    part.query(db, change, True)
    upgrade(part, db, newer)
    rows = part.query(db, ask)["Rows"]["rows"]
    if rows != [[set_to]]:
        raise RuntimeError(f"A setting did not come along with the upgrade: {rows}")
    rows = part.query(db, "SELECT value AS kept FROM havn_smoke")["Rows"]["rows"]
    if rows != [["42"]]:
        raise RuntimeError(f"The data after the upgrade does not match: {rows}")
    restored_over(part, db, part.back_up(db))
    part.run(f"nc -zw 5 {db}.db.havn.internal {port} && echo reached-again", "reached-again")
    send("Databases", "RotatePassword", name=db)
    part.wait_for("password changed", part.finished(db))
    part.query(db, "SELECT value + 1 FROM havn_smoke")
    part.answers(b"Welcome to nginx")


def postgres(part):
    setting = ("ALTER SYSTEM SET work_mem = '7MB'", "SHOW work_mem", "7MB")
    # A rule for a user of the server, whom a copy does not have, and what only
    # a superuser may own.
    policy = (["CREATE ROLE smoke_reader",
               "CREATE POLICY readers ON havn_smoke TO smoke_reader USING (true)",
               "CREATE ROLE smoke_watcher SUPERUSER",
               "CREATE FUNCTION watch() RETURNS event_trigger LANGUAGE plpgsql AS 'BEGIN END'",
               "CREATE EVENT TRIGGER watcher ON ddl_command_end EXECUTE FUNCTION watch()",
               "ALTER EVENT TRIGGER watcher OWNER TO smoke_watcher"],
              "SELECT polroles::regrole[]::text || evtowner::regrole FROM pg_policy, pg_event_trigger",
              "{smoke_reader}smoke_watcher")
    sql_database(part, "Postgres", "17.12", "18.7", 5432, setting, policy)


def mysql(part):
    setting = ("ALTER DATABASE COLLATE latin1_swedish_ci", "SELECT @@collation_database", "latin1_swedish_ci")
    sql_database(part, "MySql", "8.4.13", "9.7.4", 3306, setting)


def redis(part):
    """A linked Redis: reached by the app, backed up, restored, upgraded."""
    part.create()
    part.deploy("nginx:alpine", 1)
    db = part.app + "-db"
    send("Databases", "Create", name=db, kind="Redis", version="7.4.12", node=part.node,
         memory_mib=256, disk_gib=1, nightly=False, link=part.app)
    part.wait_for("database made and linked", part.finished(db))
    part.rollout(2)

    def ask(command, expected):
        # A comment makes it another command each time, to find its answer by.
        part.run("P=${REDIS_URL##*://}; P=${P%@*}; P=${P#*:}; "
                 f"printf 'AUTH %s\\r\\n{command}\\r\\nQUIT\\r\\n' \"$P\" "
                 f"| nc -w 3 {db}.db.havn.internal 6379 # {secrets.token_hex(3)}", expected)
    ask("SET stamp before", "+OK")
    backup = part.back_up(db)
    ask("SET stamp after", "+OK")
    send("Databases", "Restore", name=db, to=backup["at"], over_live=False)
    part.wait_for("restored to a copy", part.finished(db + "-restored"))
    ask("GET stamp", "after")
    send("Databases", "Dismiss", name=db)
    send("Databases", "Restore", name=db, to=backup["at"], over_live=True)
    part.wait_for("restored over the live data", part.finished(db))
    ask("GET stamp", "before")
    upgrade(part, db, "8.12.2")
    ask("GET stamp", "before")


def volumes(part):
    """A volume: backed up, restored over and into a new one, all as it was."""
    pages = "/usr/local/apache2/htdocs"
    part.create()
    part.deploy("httpd:alpine", 1)

    def held(snapshot):
        return [v for v in snapshot["volumes"]["list"] if v["app"] == part.app]

    def restart(count):
        """Has the app run with all its volumes."""
        send("Apps", "Restart", app=part.app, process="web")
        part.wait_for(f"runs with {count} volume(s)", lambda s: one_serves(s) and [
            len(c["volumes"]) for c in containers(s)] == [count])

    def containers(snapshot):
        return [c for c in snapshot["cluster"]["containers"] if c["app"] == part.app]

    def one_serves(snapshot):
        return snapshot["capabilities"]["proxy_targets"].get(part.app) == 1

    def inside(what, script, prints=""):
        """Runs `script` on the pages. What it printed only people are shown,
        so the app itself has to serve it."""
        said = secrets.token_hex(4)
        send("Nodes", "Run", container=containers(api())[0]["id"],
             command=f"cd {pages} && (echo {said}; {script}) > /tmp/said 2>&1; cat /tmp/said > said.txt")
        expected = f"{said}\n{prints}".encode()

        def served(_):
            with contextlib.suppress(RuntimeError, OSError):
                part.answers(expected, path="/said.txt")
                return True
        part.wait_for(what, served, 60)

    def done(volume):
        def read(snapshot):
            row = next((v for v in held(snapshot) if v["volume"]["name"] == volume), None)
            if row and not row["operation"] and one_serves(snapshot):
                if row["finished"] and not row["finished"]["ok"]:
                    raise RuntimeError(row["finished"]["text"])
                return row
        return read

    send("Config", "AddVolume", app=part.app, process="web", mount=pages, size_gib=1)
    volume = part.wait_for("volume added", held)[0]["volume"]["name"]
    restart(1)
    part.answers(b"It works!")
    look = "stat -c '%n %a %u:%g' . own; stat -c '%n %s' big; readlink link; ls -A empty | wc -l; ls more"
    was = ". 775 1234:4321\nown 640 1234:4321\nbig 20971520\nindex.html\n0\nls: more: No such file"
    inside("files of all sorts are on it",
           "echo one > index.html; mkdir empty; ln -s index.html link; echo mine > own; "
           "head -c 20971520 /dev/urandom > big; chown 1234:4321 own .; chmod 640 own; chmod 775 .; " + look, was)

    send("Volumes", "SetPause", volume=volume, on=True)
    send("Volumes", "BackUp", volume=volume)
    row = part.wait_for("backed up while the app stood still", done(volume))
    backup = row["backups"][0]
    if backup["state"] != "Done" or "runs again" not in row["finished"]["text"]:
        raise RuntimeError(f"Unexpected end of the backup: {backup} {row['finished']}")

    inside("changed since", "echo two > index.html; echo more > more; rm own big link; rmdir empty; ls more", "more")
    send("Volumes", "RestoreOver", volume=volume, backup=backup["id"], over=volume)
    row = part.wait_for("restored over it", done(volume))
    part.answers(b"one")
    inside("all is as it was, and nothing else", look, was)

    safety = next(b for b in row["backups"] if b["kind"] == "Safety")
    before = "/usr/local/apache2/before"
    send("Volumes", "RestoreAsNew", volume=volume, backup=safety["id"],
         app=part.app, process="web", mount=before)
    new = next(v["volume"]["name"] for v in held(api()) if v["volume"]["name"] != volume)
    part.wait_for("restored into a new one", done(new))
    restart(2)
    inside("the new one has what was there before", f"cat {before}/index.html {before}/more", "two\nmore")


def git(part):
    """An app built by the container engine from a public repository."""
    part.create()
    setup = dict(app=part.app, source="Repository", branch="master",
                 repository="https://github.com/crccheck/docker-hello-world", on_push=True,
                 dockerfile="Dockerfile", context="", image="", compose_file="")
    send("Deploys", "Configure", setup=setup)
    send("Deploys", "Start", app=part.app, source="repository")
    part.rollout(1)
    part.answers(b"Hello World")


@contextlib.contextmanager
def repository(part):
    """A Git repository on this computer. Yields what commits files to it and
    pushes them to Havn, and returns what git said."""
    address = f"http://havn:{os.environ['HAVN_TOKEN']}@127.0.0.1:{args.api_port}/git/{part.app}.git"
    with tempfile.TemporaryDirectory(prefix="havn-docker-smoke-", ignore_cleanup_errors=True) as copy:
        def git(*arguments):
            done = subprocess.run(["git", "-C", copy, *arguments], capture_output=True, text=True, encoding="utf-8")
            if done.returncode:
                raise RuntimeError(f"git {arguments[0]}: {done.stderr}")
            return done.stderr

        def pushed(files):
            for name, text in files.items():
                with open(os.path.join(copy, name), "w", encoding="utf-8") as file:
                    file.write(text)
            git("add", "--all")
            git("-c", "user.name=smoke", "-c", "user.email=smoke@example.com", "-c", "commit.gpgsign=false",
                "commit", "--quiet", "--message", "Change " + ", ".join(files))
            return git("push", address, "HEAD:refs/heads/main")

        git("init", "--quiet")
        yield pushed


def push(part):
    """An app built from what this computer's git pushes to Havn."""
    part.create()
    files = {
        "Dockerfile": "FROM nginx:alpine\nCOPY . /usr/share/nginx/html/\n",
        "listed.txt": "listed in .dockerignore",
        ".dockerignore": "listed.txt\n",
        "marked.txt": "marked in .gitattributes",
        ".gitattributes": "marked.txt export-ignore\n",
    }
    with repository(part) as pushed:
        for release in (1, 2):
            files["index.html"] = f"pushed page {release}"
            told = pushed(files)
            if f"remote: v{release} is live." not in told:
                raise RuntimeError("The push did not tell of a live release:\n" + told)
            say(part.what, f"release {release} was pushed")
            part.answers(f"pushed page {release}".encode())
    # As website/docs/builds.md says: the first is not applied, the second is.
    part.answers(b"listed in", path="/listed.txt")
    try:
        part.answers(b"marked in", path="/marked.txt")
    except urllib.error.HTTPError as error:
        if error.code != 404:
            raise
    else:
        raise RuntimeError("The build was sent a file marked export-ignore")


def clean_by_itself(on, keep=5):
    send("Nodes", "SetCleaning", **{"on": on, "from": 50, "keep": keep})


def cleaning(part):
    """A disk that is nearly full: old builds go, and nothing that somebody
    else put there. It changes a setting of the whole server, so run it alone."""
    part.create()
    theirs = f"theirs-{part.app}:1"
    subprocess.run(["docker", "build", "--quiet", "--tag", theirs, "-"], capture_output=True, check=True,
                   input=b"FROM nginx:alpine\nRUN echo theirs > /theirs\n")

    def offered(snapshot):
        details = snapshot["nodes"]["details"][0]
        images = next((one for one in details["leftovers"] if one["kind"] == "Images"), {"items": []})
        return [name for name, _ in images["items"]]

    try:
        with repository(part) as pushed:
            for release in (1, 2, 3):
                told = pushed({
                    "Dockerfile": "FROM nginx:alpine\nRUN head -c 9000000 /dev/urandom > /much\n"
                                  "COPY . /usr/share/nginx/html/\n",
                    "index.html": f"page {release}"})
                if f"remote: v{release} is live." not in told:
                    raise RuntimeError("The push did not tell of a live release:\n" + told)
            part.answers(b"page 3")
            clean_by_itself(False, keep=2)
            old = part.wait_for("the oldest build is offered", lambda s: [
                name for name in offered(s) if f"/{part.app}:" in name], 90)
            if len(old) != 1 or theirs not in offered(api()) or len(part.builds()) != 3:
                raise RuntimeError(f"Offered: {offered(api())}, there: {part.builds()}")
            clean_by_itself(True, keep=2)
            told = part.wait_for("Havn cleaned up by itself", lambda s: [
                line["text"] for line in s["nodes"]["details"][0]["log"] if "so Havn removed" in line["text"]
                and "unused images" in line["text"]], 120)
            part.wait_for("the build is gone", lambda _: len(part.builds()) == 2, 30)
            say(part.what, "; ".join(line["text"] for line in api()["nodes"]["details"][0]["log"][:3]))
            if old[0] in part.builds() or len(told) != 1:
                raise RuntimeError(f"There: {part.builds()}, told: {told}")
            docker("image", "inspect", theirs, "nginx:alpine")
            part.answers(b"page 3")
            try:
                send("Apps", "Rollback", app=part.app, to=1)
            except RuntimeError as error:
                if "was removed to make room" not in str(error):
                    raise
            else:
                raise RuntimeError("Went back to a release without an image")
            send("Apps", "Rollback", app=part.app, to=2)
            part.rollout(4)
            part.answers(b"page 2")
            pushed({"index.html": "page 5"})
            part.answers(b"page 5")
    finally:
        clean_by_itself(False)
        docker("rmi", "--force", theirs)


def storage(part):
    """A bucket, over the S3 protocol, and an app that uses it."""
    bucket = part.app
    endpoint = api()["storage"]["endpoint"]
    if not endpoint:
        raise RuntimeError("Object storage is off: start the server with --storage")
    send("Storage", "CreateBucket", name=bucket)
    key = send("Storage", "CreateKey", label="smoke", bucket=bucket, read_only=False)
    fresh = api()["storage"]["fresh"] or {}
    say("storage", f"bucket and key made ({sorted(fresh)}, {sorted(k for k, v in key.items() if v)})")
    s3 = S3(endpoint, fresh["id"], fresh["secret"])
    s3.call("PUT", f"/{bucket}/a/hello.txt", b"hello from a real client")
    if s3.call("GET", f"/{bucket}/a/hello.txt") != b"hello from a real client":
        raise RuntimeError("The object came back different")
    if b"<Key>a/hello.txt</Key>" not in s3.call("GET", f"/{bucket}/", query="list-type=2"):
        raise RuntimeError("The object is not listed")
    say("storage", "an object went in and came back")
    part.create()
    part.deploy("nginx:alpine", 1)
    send("Storage", "Link", bucket=bucket, app=part.app)
    part.rollout(2)
    part.run("test -n \"$AWS_SECRET_ACCESS_KEY\" && echo bucket=$S3_BUCKET", "bucket=" + bucket)


class S3:
    """Just enough of an S3 client, signed by hand."""

    def __init__(self, endpoint, key, secret):
        self.endpoint, self.key, self.secret = endpoint.rstrip("/"), key, secret

    def call(self, method, path, body=b"", query=""):
        now = datetime.datetime.now(datetime.timezone.utc)
        day, stamp = now.strftime("%Y%m%d"), now.strftime("%Y%m%dT%H%M%SZ")
        host, digest = self.endpoint.split("://")[1], hashlib.sha256(body).hexdigest()
        names = "host;x-amz-content-sha256;x-amz-date"
        if query and "=" not in query:
            query += "="
        canonical = (f"{method}\n{path}\n{query}\nhost:{host}\nx-amz-content-sha256:{digest}\n"
                     f"x-amz-date:{stamp}\n\n{names}\n{digest}")
        scope = f"{day}/us-east-1/s3/aws4_request"
        text = f"AWS4-HMAC-SHA256\n{stamp}\n{scope}\n{hashlib.sha256(canonical.encode()).hexdigest()}"
        key = ("AWS4" + self.secret).encode()
        for piece in (day, "us-east-1", "s3", "aws4_request"):
            key = hmac.new(key, piece.encode(), hashlib.sha256).digest()
        signature = hmac.new(key, text.encode(), hashlib.sha256).hexdigest()
        request = urllib.request.Request(
            self.endpoint + path + ("?" + query if query else ""), body or None, method=method,
            headers={"x-amz-date": stamp, "x-amz-content-sha256": digest,
                     "Authorization": f"AWS4-HMAC-SHA256 Credential={self.key}/{scope}, "
                                      f"SignedHeaders={names}, Signature={signature}"})
        with http.open(request, timeout=30) as response:
            return response.read()


def certificates(part):
    """A domain of its own, its certificate, and https."""
    part.create()
    part.deploy("nginx:alpine", 1)
    domain = part.app + ".smoke.test"
    send("Config", "AddDomain", app=part.app, host=domain)

    def serving(snapshot):
        config = next(c for c in snapshot["config"]["apps"] if c["app"] == part.app)
        found = next(d for d in config["domains"] if d["host"] == domain)
        issuing = found["state"].get("Issuing") if isinstance(found["state"], dict) else None
        if issuing and issuing["failing"]:
            raise RuntimeError(str(issuing["failing"]))
        return found["state"] == "Serving" and found["cert"]
    cert = part.wait_for("certificate issued", serving)
    if "LetsEncrypt" not in cert:
        raise RuntimeError(f"Unexpected certificate: {cert}")
    # Which authority signed it is the ACME server's business; the name is ours.
    context = ssl.create_default_context(cafile=args.acme_root)
    with socket.create_connection(("127.0.0.1", args.proxy_https_port), timeout=10) as plain:
        with context.wrap_socket(plain, server_hostname=domain) as secure:
            secure.sendall(f"GET / HTTP/1.1\r\nHost: {domain}\r\nConnection: close\r\n\r\n".encode())
            answer = b""
            while piece := secure.recv(65536):
                answer += piece
    if b"Welcome to nginx" not in answer:
        raise RuntimeError(f"Unexpected answer over https: {answer[:200]}")
    say("certificates", "served over https with a checked certificate")


def scan(part):
    """An image is scanned once, and stopped if there is a key in it."""
    send("System", "SetRule", rule="SecretScan", on=True)
    part.create()
    part.deploy("nginx:alpine", 1)
    result = part.mine(api())["releases"][0]["scan"]["result"]
    if "Ok" not in result or result["Ok"]["gap"]:
        raise RuntimeError(f"Unexpected scan: {result}")
    say("scan", f"found {result['Ok']['holes']} holes, the critical ones first")
    part.deploy("nginx:alpine", 2)
    if "It is not scanned again." not in "\n".join(part.log(2)):
        raise RuntimeError("The same image was scanned twice")

    key = "AKIA" + "".join(secrets.choice("ABCDEFGHJKMNPQRSTUVWXYZ234567") for _ in range(16))
    with repository(part) as pushed:
        pushed({"Dockerfile": "FROM nginx:alpine\nCOPY login /srv/login\nRUN rm /srv/login\n",
                "login": f"aws_access_key_id = {key}\n"})
    part.rollout(3, failure="AWS Access Key ID in /srv/login")
    log = "\n".join(part.log(3))
    if key in log:
        raise RuntimeError("The log shows the key that was found")
    stopped = next(d["id"] for d in api()["deploys"] if d["app"] == part.app and d["release"] == 3)
    try:
        send("Deploys", "Anyway", id=stopped)
    except RuntimeError as refusal:
        say("scan", f"a token cannot go on: {refusal}")
    else:
        raise RuntimeError("A token may deploy what a scan stopped")
    send("System", "SetRule", rule="SecretScan", on=False)
    if args.start and shutil.which("docker"):
        web = docker("ps", "-q", "--filter", f"name=havn-{part.app}-web")
        label = "label=havn.installation=" + docker("inspect", "-f", '{{index .Config.Labels "havn.installation"}}', web)
        part.wait_for("the scanner is gone", lambda _: not docker(
            "ps", "-aq", "--filter", "label=havn.scan", "--filter", label), 60)
        # Nobody would look for the 1.8 GB of a server that is gone.
        docker("volume", "rm", *docker("volume", "ls", "-q", "--filter", "name=havn-scanner", "--filter", label).split())


def basic(user, variable):
    """Signs in with a password that Havn made up."""
    def headers(env):
        login = f"{user}:{env[variable]}".encode()
        return {"Authorization": "Basic " + base64.b64encode(login).decode()}
    return headers


# What the marketplace has: a page of each program, what is on it, and how to
# sign in to see it, if Havn made up the password.
MARKET = {
    "wordpress": ("/wp-admin/install.php", b"WordPress", None),
    "ghost": ("/ghost/api/admin/authentication/setup/", b'"status":false', None),
    "directus": ("/admin/login", b"Directus", None),
    "nextcloud": ("/ocs/v2.php/cloud/user?format=json", b'"id":"admin"',
                  lambda env: {**basic("admin", "NEXTCLOUD_ADMIN_PASSWORD")(env), "OCS-APIRequest": "true"}),
    "filebrowser": ("/login", b"File Browser", None),
    "meilisearch": ("/keys", b'"results"', lambda env: {"Authorization": "Bearer " + env["MEILI_MASTER_KEY"]}),
    "qdrant": ("/collections", b'"status":"ok"', lambda env: {"api-key": env["QDRANT__SERVICE__API_KEY"]}),
    "uptime-kuma": ("/setup", b"Uptime Kuma", None),
    "grafana": ("/api/user", b'"login":"admin"', basic("admin", "GF_SECURITY_ADMIN_PASSWORD")),
    "umami": ("/login", b"Umami", None),
    "n8n": ("/setup", b"n8n", None),
    "nocodb": ("/dashboard", b"NocoDB", None),
    "gitea": ("/", b"Gitea", None),
    "miniflux": ("/v1/me", b'"username":"admin"', basic("admin", "ADMIN_PASSWORD")),
    "vaultwarden": ("/", b"Vaultwarden", None),
}


def marketplace(part):
    """Installs what the marketplace offers, restarts each and deploys it again."""
    def images():
        form = "{{.Repository}}:{{.Tag}} {{.ID}}"
        return dict(line.split() for line in docker("images", "--no-trunc", "--format", form).splitlines())

    def attempted(item):
        one = Part(item)
        image = None
        try:
            send("Apps", "Install", item=item, name=one.app)
            deploy = next(d for d in api()["deploys"] if d["app"] == one.app)
            image = deploy["source"].removeprefix("image ")
            installed(one, item)
            return None
        except (RuntimeError, TimeoutError, OSError, subprocess.CalledProcessError) as error:
            say(item, f"FAIL {type(error).__name__}: {error}")
            return item
        finally:
            if image:
                one.tidy()
                docker("rmi", "-f", image)
    before = images()
    items = args.only.split(",") if args.only else MARKET
    # A few at a time: they are large, and so is what they need of memory.
    with concurrent.futures.ThreadPoolExecutor(3) as several:
        failed = [item for item in several.map(attempted, items) if item]
    # Those of the databases, which several of them used. What another part
    # beside this one runs still stays.
    for name, image in images().items():
        if name not in before and image not in before.values():
            subprocess.run(["docker", "rmi", "-f", image], capture_output=True, check=False)
    if failed:
        raise RuntimeError("did not work: " + ", ".join(failed))


def installed(one, item):
    path, expected, sign_in = MARKET[item]

    def container():
        return docker("ps", "-q", "--filter", f"name=havn-{one.app}-web")

    def shown(_):
        lines = docker("inspect", "-f", "{{range .Config.Env}}{{println .}}{{end}}", container()).splitlines()
        env = dict(line.split("=", 1) for line in lines if "=" in line)
        with contextlib.suppress(RuntimeError, OSError):
            return one.answers(expected, path=path, headers=sign_in(env) if sign_in else {})
    one.rollout(1)
    one.wait_for("its page is there", shown, 60)
    # What it wrote at the first start does not keep it from starting again.
    def since():
        # None while it is between the two.
        running = container()
        return docker("inspect", "-f", "{{.State.StartedAt}}", running) if running else None
    first = since()
    send("Apps", "Restart", app=one.app, process="web")
    one.wait_for("it was started again", lambda _: since() not in (None, first), 120)
    # Some images check themselves only once a minute.
    one.wait_for("its page is there again", shown, 120)
    memory = docker("stats", "--no-stream", "--format", "{{.MemUsage}}", container())
    # Some do not start while the first copy has the volumes open: Havn stops
    # that one first, without being asked to.
    source = next(d for d in api()["deploys"] if d["app"] == one.app)["source"]
    send("Deploys", "Start", app=one.app, source=source)
    one.rollout(2)
    one.wait_for("the next release has its page too", shown, 120)
    say(item, f"PASS, with {memory} of memory")


USUAL = [deploys, processes, locked, postgres, mysql, redis, volumes, git, push, storage]
PARTS = {part.__name__: part for part in [*USUAL, certificates, scan, marketplace, cleaning]}


def attempt(what, failures):
    name = what.__name__
    try:
        part = Part(name)
        what(part)
        say(name, "PASS")
        part.tidy()
    except Exception as error:  # noqa: BLE001 - every part reports by itself
        failures.append(name)
        say(name, f"FAIL {type(error).__name__}: {error}")
        if not isinstance(error, (RuntimeError, TimeoutError)):
            traceback.print_exc()


def run(chosen):
    """Runs the parts side by side and returns the names of those that failed."""
    caps = api()["capabilities"]
    if not (caps["proxy"] and caps["http_probes"]):
        raise SystemExit("Requires a server on a container engine, with --proxy and no development upstream")
    failures = []
    threads = [threading.Thread(target=attempt, args=(part, failures)) for part in chosen]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join()
    return failures


class Server:
    """A server of our own, on free ports, with everything on."""

    def __init__(self, binary):
        held = [socket.create_server(("127.0.0.1", 0)) for _ in range(4)]
        serve, plain, secure, objects = (one.getsockname()[1] for one in held)
        for one in held:
            one.close()
        args.api_port, args.proxy_port, args.proxy_https_port = serve, plain, secure
        os.environ["HAVN_TOKEN"] = os.environ["HAVN_BOOTSTRAP_TOKEN"] = "havn_" + secrets.token_hex(24)
        self.folder = tempfile.mkdtemp(prefix="havn-docker-smoke-")
        self.log = os.path.join(self.folder, "server.log")
        self.command = [
            os.path.abspath(binary), "server", "--data-dir", os.path.join(self.folder, "data"),
            "--listen", f"127.0.0.1:{serve}", "--storage-listen", f"127.0.0.1:{objects}",
            "--proxy", "--proxy-http", f"127.0.0.1:{plain}", "--proxy-https", f"127.0.0.1:{secure}"]
        self.start()
        # It would remove images that were on this computer before, once an app
        # here has used them. The part `cleaning` switches it on for itself.
        clean_by_itself(False)

    def start(self):
        with open(self.log, "ab") as output:
            self.process = subprocess.Popen(self.command, stdout=output, stderr=subprocess.STDOUT)
        for _ in range(120):
            with contextlib.suppress(OSError):
                return api()
            if self.process.poll() is not None:
                break
            time.sleep(0.5)
        self.crash()
        raise SystemExit("The server did not start:\n" + self.said())

    def crash(self):
        self.process.kill()
        self.process.wait(15)

    def said(self):
        with open(self.log, encoding="utf-8") as log:
            return log.read()

    def end(self):
        """Stops it, and returns what was wrong with it."""
        self.process.terminate()
        code = self.process.wait(60)
        wrong = []
        # Windows has no way to ask it to stop: there it is ended.
        if os.name == "posix" and code != 0:
            wrong.append(f"stopping the server (exit {code})")
        complaints = [line for line in self.said().splitlines() if re.search(r"\b(WARN|ERROR)\b", line)]
        if complaints:
            wrong.append("the server's log")
            print("\n".join(complaints[:20]))
        return wrong


def crash(part):
    """The server dies in the middle of a deploy and is started again."""
    part.create()
    part.deploy("nginx:alpine", 1)
    send("Config", "SetReleaseCommand", app=part.app, command="echo moving-$((40+2)); sleep 8; echo moved-$((40+2))")
    send("Deploys", "Start", app=part.app, source="image httpd:alpine")
    part.wait_for("its release command runs", lambda _: "moving-42" in part.log(2))
    ours.crash()
    ours.start()
    say("crash", "the server is back")
    part.rollout(2)
    log = part.log(2)
    if (log.count("moving-42"), log.count("moved-42")) != (1, 1):
        raise RuntimeError("The release command did not run once:\n" + "\n".join(log))
    part.wait_for("one container serves it", lambda s: [
        c["release"] for c in s["cluster"]["containers"] if c["app"] == part.app] == [2])
    part.answers(b"It works!")


@contextlib.contextmanager
def s3_server(name, secret):
    """An S3 server that is not Havn's, in a container, and its address."""
    docker("run", "-d", "--name", name, "-p", "127.0.0.1::7070", "-e", "ROOT_ACCESS_KEY=smoke",
           "-e", "ROOT_SECRET_KEY=" + secret, "versity/versitygw:v1.12.0", "posix", "/tmp")
    try:
        endpoint = "http://" + docker("port", name, "7070")
        for _ in range(60):
            try:
                S3(endpoint, "smoke", secret).call("GET", "/")
                break
            except OSError:
                time.sleep(0.5)
        yield endpoint
    finally:
        docker("rm", "-fv", name)


def elsewhere(part):
    """Backups go to an S3 server. What is then lost here is fetched back."""
    secret = secrets.token_hex(16)
    part.create()
    with s3_server(part.app + "-target", secret) as endpoint:
        S3(endpoint, "smoke", secret).call("PUT", "/backups")
        login = dict(user="smoke", secret=secret, endpoint=endpoint, region="")
        send("Databases", "SetTarget", url="s3://backups/data", login=login)
        database_from_elsewhere(part)
        bucket_from_elsewhere(part)
        volume_from_elsewhere(part)
        send("Databases", "DropTarget")
        havn_from_elsewhere(part, login)


def database_from_elsewhere(part):
    db = part.app + "-db"
    send("Databases", "Create", name=db, kind="Postgres", version="17.12", node=part.node,
         memory_mib=512, disk_gib=2, nightly=True, link="")
    part.wait_for("database made", part.finished(db))
    part.query(db, "CREATE TABLE havn_smoke AS SELECT 42 AS value", True)
    backup = part.back_up(db)
    part.wait_for("its backup is there too", lambda s: next(
        b for b in part.database(s, db)["backups"] if b["id"] == backup["id"])["copied"])
    os.remove(os.path.join(ours.folder, "data", "backups", db, f"{backup['id']}.dump"))
    part.query(db, "UPDATE havn_smoke SET value = 7", True)
    send("Databases", "Restore", name=db, to=backup["at"], over_live=True)
    part.wait_for("restored from there", part.finished(db))
    rows = part.query(db, "SELECT value FROM havn_smoke")["Rows"]["rows"]
    if rows != [["42"]]:
        raise RuntimeError(f"What came back does not match: {rows}")


def bucket_from_elsewhere(part):
    send("Storage", "CreateBucket", name=part.app)
    send("Storage", "CreateKey", label="smoke", bucket=part.app, read_only=False)
    storage = api()["storage"]
    here = S3(storage["endpoint"], storage["fresh"]["id"], storage["fresh"]["secret"])
    large = secrets.token_bytes(12 * 1024 * 1024)
    objects = {f"/{part.app}/large": large, f"/{part.app}/small": b"as it was"}
    for path, content in objects.items():
        here.call("PUT", path, content)
    send("Storage", "CopyNow", name=part.app)
    copies = part.wait_for("the bucket is there too", lambda s: part.bucket(s)["copies"])
    here.call("DELETE", f"/{part.app}/large")
    here.call("PUT", f"/{part.app}/small", b"overwritten")
    send("Storage", "PutBack", name=part.app, to=copies[0])
    ended = part.wait_for("it was put back", lambda s: part.bucket(s)["put_back"])
    if not ended["ok"]:
        raise RuntimeError(ended["text"])
    for path, content in objects.items():
        if here.call("GET", path) != content:
            raise RuntimeError(f"{path} did not come back as it was")


def volume_from_elsewhere(part):
    pages = "/usr/share/nginx/html"
    part.deploy("nginx:alpine", 1)
    send("Config", "AddVolume", app=part.app, process="web", mount=pages, size_gib=1)

    def row(snapshot):
        return next((v for v in snapshot["volumes"]["list"] if v["app"] == part.app), None)
    volume = part.wait_for("volume added", row)["volume"]["name"]
    # The volume begins with what the image has there, and is changed twice.
    for text in ("as it was", "changed since"):
        send("Config", "SetCommand", app=part.app, process="web",
             command=f"echo '{text}' > {pages}/index.html; exec nginx -g 'daemon off;'")
        part.rollout(2 if text == "as it was" else 3)
        part.answers(text.encode())
        if text == "as it was":
            send("Volumes", "BackUp", volume=volume)
            backup = part.wait_for("the volume is there too", lambda s: next(
                (b for b in row(s)["backups"] if b["copied"]), None))
    here = os.path.join(ours.folder, "data", "volumes", volume)
    for name in os.listdir(here):
        os.remove(os.path.join(here, name))
    send("Config", "SetCommand", app=part.app, process="web", command="")
    part.rollout(4)
    part.answers(b"changed since")
    send("Volumes", "RestoreOver", volume=volume, backup=backup["id"], over=volume)
    ended = part.wait_for("the volume was fetched and put back", lambda s: not row(s)["operation"] and row(s)["finished"])
    if not ended["ok"]:
        raise RuntimeError(ended["text"])
    part.wait_for("the app runs again", lambda s: s["capabilities"]["proxy_targets"].get(part.app) == 1)
    part.answers(b"as it was")


def havn_from_elsewhere(part, login):
    send("System", "SetBackupTarget", address="s3://backups/havn", login=login)
    folder = os.path.join(ours.folder, "restored")

    def havn(*arguments):
        done = subprocess.run([ours.command[0], *arguments], capture_output=True, text=True, encoding="utf-8",
                              env=dict(os.environ, HAVN_TARGET_SECRET=login["secret"]))
        if done.returncode:
            raise RuntimeError(f"havn {arguments[0]}: {done.stdout}{done.stderr}")
        return done.stdout
    key = os.path.join(ours.folder, "key.txt")
    with open(key, "w", encoding="utf-8") as file:
        file.write(havn("key:export", "--data-dir", os.path.join(ours.folder, "data")))

    def restored(_):
        # A new target gets a backup at once. Until then nothing is there.
        with contextlib.suppress(RuntimeError):
            return havn("restore", "--from", "s3://backups/havn", "--user", login["user"], "--endpoint",
                        login["endpoint"], "--key", key, "--data-dir", folder)
    part.wait_for("Havn's own data came back from there", restored, 60)
    with open(os.path.join(folder, "state.json"), encoding="utf-8") as state:
        if part.app not in state.read():
            raise RuntimeError("What came back does not know the app")


ALONE = [crash, elsewhere]


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--start", metavar="HAVN", help="the havn program to start for the check")
    parser.add_argument("--api-port", type=int)
    parser.add_argument("--proxy-port", type=int)
    parser.add_argument("--proxy-https-port", type=int, default=443)
    parser.add_argument("--acme-root", help="the root certificate of the ACME server, as a PEM file")
    parser.add_argument("--only", help="the entries that the marketplace part tries, with commas between them")
    parser.add_argument("parts", nargs="*", metavar="part",
                        help=", ".join([*PARTS, *(part.__name__ for part in ALONE)]))
    args = parser.parse_args()
    unknown = set(args.parts) - set(PARTS) - {part.__name__ for part in ALONE if args.start}
    if unknown:
        parser.error(f"no such part: {', '.join(sorted(unknown))}")
    if not args.start and not (args.api_port and args.proxy_port):
        parser.error("give --start, or the ports of a server that runs")
    chosen = [PARTS[name] for name in args.parts if name in PARTS] if args.parts else USUAL
    if args.start:
        ours = Server(args.start)
        try:
            failed = run(chosen)
            # Not beside the others: they are about the whole server.
            for alone in ALONE:
                if not args.parts or alone.__name__ in args.parts:
                    attempt(alone, failed)
        finally:
            wrong = ours.end()
        failed += wrong
        if failed:
            print("The server's data and log are in", ours.folder)
        else:
            shutil.rmtree(ours.folder, ignore_errors=True)
    else:
        failed = run(chosen)
    say("result", "FAILED: " + ", ".join(sorted(failed)) if failed else "everything passed")
    sys.exit(1 if failed else 0)
