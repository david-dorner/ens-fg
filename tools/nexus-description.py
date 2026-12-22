"""Puts docs/nexus/description.bbcode on the Nexus Mods page.

Only the description is sent (PATCH /v3/mods/{id}); the API leaves everything else as it is.
It never overwrites text it does not know: the page has to match the file as it is or was in some
commit. If somebody edited the page on the website, it stops and shows the difference; copy
that text into the file first, commit it, then commit the change on top.

NEXUSMODS_API_KEY set: update the page. Not set, or --check: only compare.
"""
import difflib, html, json, os, subprocess, sys, time, urllib.error, urllib.request

URL = "https://api.nexusmods.com/v3/mods/24958054957566"
FILE = "docs/nexus/description.bbcode"


def norm(text):
    """The text as in the editor: Nexus returns it with <br /> and HTML entities."""
    text = text.replace("\r", "").replace("\n<br />", "\n").replace("<br />", "\n")
    return "\n".join(line.rstrip() for line in html.unescape(text).split("\n")).strip()


def call(method="GET", body=None, key=None):
    headers = {"User-Agent": "ens-fg-release", "Content-Type": "application/json"}
    if key:
        headers["apikey"] = key
    data = json.dumps(body).encode() if body else None
    with urllib.request.urlopen(urllib.request.Request(URL, data, headers, method=method), timeout=30) as r:
        return r.read()


def live():
    return norm(json.loads(call())["data"]["description"])


def git(*args):
    return subprocess.run(["git", *args], check=True, capture_output=True).stdout.decode("utf-8")


def main():
    with open(FILE, encoding="utf-8") as f:
        want = norm(f.read())
    if len(want) < 500:
        sys.exit(f"{FILE} is empty or cut off: nothing sent")
    now = live()
    if now == want:
        print("The page already has this description.")
        return
    known = [norm(git("show", f"{c}:{FILE}")) for c in git("log", "--diff-filter=AM", "--format=%H", "--", FILE).split()]
    if now not in known:
        print("\n".join(difflib.unified_diff(known[0].split("\n") if known else [], now.split("\n"), FILE, "Nexus page", lineterm="", n=0)))
        sys.exit("The page was edited on the website: nothing sent. Copy that text into the file first.")
    print("\n".join(difflib.unified_diff(now.split("\n"), want.split("\n"), "Nexus page", FILE, lineterm="", n=0)))
    key = os.environ.get("NEXUSMODS_API_KEY")
    if not key or "--check" in sys.argv:
        print("Check only: nothing sent.")
        return
    try:
        call("PATCH", {"description": want}, key)
    except urllib.error.HTTPError as e:
        sys.exit(f"Nexus refused the change: {e.code} {e.read().decode(errors='replace')[:500]}")
    for _ in range(6):
        if live() == want:
            print("Description updated.")
            return
        time.sleep(5)
    sys.exit("Nexus accepted the change, but the page does not show exactly this text: please look at it.")


main()
