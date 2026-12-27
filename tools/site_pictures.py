"""Takes the pictures of the web UI that the website shows.

    cargo xtask site                          # or dist: leaves the UI's bundle in ui/dist
    python tools/site_pictures.py             # all of them, into website/pictures
    python tools/site_pictures.py fleet app   # only these

The UI runs on its simulated cluster in a headless Edge or Chrome. It is the
same at every start, so a picture only changes when the UI does. Needs Pillow
(`pip install pillow`) to make the files small.
"""

import argparse
import functools
import http.server
import json
import shutil
import subprocess
import sys
import tempfile
import threading
from pathlib import Path

from PIL import Image

ROOT = Path(__file__).resolve().parent.parent
BUNDLE = ROOT / "ui" / "dist" / "public"
PICTURES = ROOT / "website" / "pictures"

# Each picture: the page, the height of the window, and the buttons pressed
# first, by their words.
WIDTH = 1280
SHOTS = {
    "fleet": ("/", 860, []),
    "app": ("/apps/shop", 860, []),
    "deploy": ("/apps/shop/deploy", 860, ["Deploy now"]),
    "variables": ("/apps/shop/variables", 860, []),
    "domains": ("/apps/shop/domains", 860, []),
    "jobs": ("/apps/shop/jobs", 860, ["New job"]),
    "logs": ("/apps/shop/logs", 860, []),
    "marketplace": ("/marketplace", 860, []),
    "new-database": ("/databases/new", 860, []),
    "volume": ("/volumes/reports-var-cache-reports", 860, []),
    "storage": ("/storage", 700, []),
    "attention": ("/attention", 860, []),
    "analytics": ("/analytics", 860, []),
    "tokens": ("/admin/tokens", 860, []),
    "people": ("/admin/people", 860, []),
    "havn-itself": ("/admin/system", 860, []),
}

BROWSERS = [
    "msedge",
    "google-chrome",
    "chromium",
    r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
    r"C:\Program Files\Google\Chrome\Application\chrome.exe",
    "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
]

# The demo's own controls are not part of Havn, so no picture shows them, nor
# the room for a scroll bar that is not in the picture.
# Buttons are pressed one after the other, once each is there.
SCRIPT = """
<style>
.demo { display: none !important }
html { scrollbar-gutter: auto !important }
</style>
<script>
const presses = %s;
const press = () => {
  if (!presses.length) return;
  const words = presses[0];
  const button = [...document.querySelectorAll("button, a, summary")]
    .find((one) => one.textContent.trim() === words && !one.disabled);
  if (button) { button.click(); presses.shift(); }
  setTimeout(press, 300);
};
setTimeout(press, 1500);
</script>
</head>"""


class Demo(http.server.SimpleHTTPRequestHandler):
    """The bundle, with the UI at every address, as Havn serves it."""

    def __init__(self, *args, presses: list[str]):
        # The class this one extends answers the request while it is made.
        self.presses = presses
        super().__init__(*args, directory=str(BUNDLE))

    def do_GET(self):
        if self.path.startswith("/assets/"):
            super().do_GET()
            return
        page = (BUNDLE / "index.html").read_text(encoding="utf-8")
        page = page.replace("</head>", SCRIPT % json.dumps(self.presses), 1).encode()
        self.send_response(200)
        self.send_header("content-type", "text/html; charset=utf-8")
        self.send_header("content-length", str(len(page)))
        self.end_headers()
        self.wfile.write(page)

    def log_message(self, *_):
        pass


def browser() -> str:
    for name in BROWSERS:
        found = shutil.which(name) or (name if Path(name).exists() else None)
        if found:
            return found
    sys.exit("There is no Edge or Chrome on this computer to take the pictures with.")


def take(name: str, out: Path) -> None:
    route, height, presses = SHOTS[name]
    demo = functools.partial(Demo, presses=presses)
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), demo)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as folder:
        raw = Path(folder) / "raw.png"
        subprocess.run(
            [
                browser(),
                "--headless=new",
                "--disable-gpu",
                "--no-first-run",
                "--hide-scrollbars",
                "--force-device-scale-factor=2",
                f"--window-size={WIDTH},{height}",
                f"--virtual-time-budget={4000 + 1500 * len(presses)}",
                f"--user-data-dir={folder}/profile",
                f"--screenshot={raw}",
                f"http://127.0.0.1:{server.server_port}{route}",
            ],
            check=True,
            timeout=60,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        picture = Image.open(raw).convert("RGB")
        # Few colours are on a screen: a palette halves the file unseen.
        picture = picture.quantize(256, dither=Image.Dither.NONE)
        out.mkdir(parents=True, exist_ok=True)
        file = out / f"{name}.png"
        picture.save(file, optimize=True)
    server.shutdown()
    print(f"{name}: {file.stat().st_size // 1024} KiB")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("names", nargs="*", metavar="name", help="which pictures; all when left out")
    parser.add_argument("--out", type=Path, default=PICTURES, help="the folder they go to")
    args = parser.parse_args()
    if unknown := [name for name in args.names if name not in SHOTS]:
        parser.error(f"no such picture: {', '.join(unknown)}")
    if not (BUNDLE / "index.html").exists():
        sys.exit("The web UI is not built: run `cargo xtask site` first.")
    for name in args.names or SHOTS:
        take(name, args.out)


if __name__ == "__main__":
    main()
