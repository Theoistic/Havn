"""Run an isolated mock server, mix reads and writes, kill it and verify recovery."""
import argparse
import concurrent.futures
import http.client
import json
import math
import os
from pathlib import Path
import secrets
import socket
import subprocess
import tempfile
import time


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--clients", type=int, default=12)
    parser.add_argument("--reads", type=int, default=30)
    parser.add_argument("--writes", type=int, default=20)
    parser.add_argument("--baseline", action="store_true", help="skip failure injection on older binaries")
    args = parser.parse_args()
    if min(args.clients, args.reads, args.writes) < 1:
        parser.error("counts must be positive")
    token = secrets.token_hex(32)
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]

    def connect():
        return http.client.HTTPConnection("127.0.0.1", port, timeout=30)

    def request(conn, num=None):
        body = None
        if num is not None:
            body = json.dumps({"id": num, "command": {"Apps": {"Create": {"name": f"shop-{num}"}}}})
        conn.request("POST" if body else "GET",
                     "/api/ui/v1/" + ("commands" if body else "snapshot"), body,
                     {"Authorization": "Bearer " + token, "Content-Type": "application/json"})
        response = conn.getresponse()
        raw = response.read()
        if response.status != 200:
            raise RuntimeError(f"HTTP {response.status}")
        result = json.loads(raw)
        if body:
            if "Err" in result["outcome"]:
                raise RuntimeError(result["outcome"]["Err"]["message"])
        else:
            return result["snapshot"]

    def work(writer):
        conn = connect()
        times = []
        try:
            for i in range(args.writes if writer else args.reads):
                start = time.perf_counter()
                request(conn, i + 1 if writer else None)
                times.append(1000 * (time.perf_counter() - start))
            return times
        finally:
            conn.close()

    def report(label, times):
        times.sort()
        print(f"{len(times)} {label} p50={times[len(times)//2]:.1f}ms "
              f"p95={times[math.ceil(len(times)*.95)-1]:.1f}ms max={times[-1]:.1f}ms", flush=True)

    with tempfile.TemporaryDirectory(prefix="havn-load-") as folder:
        data = Path(folder)
        audit = data / "audit.jsonl"
        for phase in ([0, 2] if args.baseline else [0, 1, 2]):
            start = time.monotonic()
            proc = subprocess.Popen(
                [str(args.binary.resolve()), "server", "--runtime", "mock", "--node-name", "test",
                 "--data-dir", folder, "--listen", f"127.0.0.1:{port}"],
                env=dict(os.environ, HAVN_BOOTSTRAP_TOKEN=token),
                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            try:
                while True:
                    if proc.poll() is not None or time.monotonic() - start > 90:
                        raise RuntimeError("server failed to start")
                    try:
                        snap = request(connect())
                        break
                    except ConnectionRefusedError:
                        time.sleep(.05)
                print(f"ready in {time.monotonic() - start:.2f}s", flush=True)
                if not phase:
                    if not args.baseline:
                        audit.mkdir()
                    with concurrent.futures.ThreadPoolExecutor(args.clients + 1) as pool:
                        readers = [pool.submit(work, False) for _ in range(args.clients)]
                        writer = pool.submit(work, True)
                        report("writes", writer.result())
                        report("reads", [t for r in readers for t in r.result()])
                    if not args.baseline:
                        caps = request(connect())["capabilities"]
                        assert caps["audit_backlog"] == args.writes and caps["audit_pending"]
                        assert caps["persistent"] and caps["last_saved"] is not None
                        assert not caps["proxy"] and not caps["http_probes"]
                elif phase == 1:
                    assert snap["capabilities"]["audit_pending"]
                    assert snap["capabilities"]["audit_backlog"] == args.writes
                    assert len(snap["apps"]) == args.writes
                    print("PASS read access after restart with log still blocked", flush=True)
                else:
                    assert {a["name"] for a in snap["apps"]} == {
                        f"shop-{n+1}" for n in range(args.writes)}
                    ids = [json.loads(line)["id"] for line in audit.read_bytes().splitlines()]
                    assert ids == list(range(1, args.writes + 1))
                    if not args.baseline:
                        assert not snap["capabilities"]["audit_pending"]
                        assert snap["capabilities"]["audit_backlog"] == 0
                    print("PASS all acknowledged apps and audit IDs recovered exactly once")
            finally:
                proc.kill()
                proc.wait(timeout=15)
            if phase == 1:
                audit.rmdir()


if __name__ == "__main__":
    main()
