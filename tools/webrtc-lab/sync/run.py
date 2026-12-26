#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""How exactly a browser plays, up to the edge of its audio output.

    run.py own|buffer|both|reference TEST_PROGRAM FOLDER SECONDS [LOSS]
    run.py judge FOLDER

Without CARD, what the browser says about its output is believed. With CARD=PIPE, the sound itself is
measured, as it leaves for the virtual sound card (see card.py). PPM is how much too fast that card is.
HINT is the latencyHint of the page, as JSON. CARD_RATE is the rate of the card. CHROMIUM is another program than `chromium`. With SANDBOX, it keeps its sandbox.
"""
import array, http.server, json, math, operator, os, pathlib, secrets, shutil, signal, statistics, subprocess, sys, tempfile, threading, time, urllib.parse

HERE = pathlib.Path(__file__).parent
sys.path.insert(0, str(HERE.parent))
import run as lab  # noqa: E402

raw = lambda: time.clock_gettime_ns(time.CLOCK_MONOTONIC_RAW)


def cpu_seconds(root):
    """Of a process and all below it that are still there."""
    children, own = {}, {}
    for entry in os.listdir("/proc"):
        if entry.isdigit():
            try:
                fields = open(f"/proc/{entry}/stat").read().rsplit(")", 1)[1].split()
            except OSError:
                continue
            children.setdefault(int(fields[1]), []).append(int(entry))
            own[int(entry)] = (int(fields[11]) + int(fields[12])) / os.sysconf("SC_CLK_TCK")
    todo, total = [root], 0
    while todo:
        one = todo.pop()
        total += own.get(one, 0)
        todo += children.get(one, [])
    return total


def card_of(folder):
    if "CARD" not in os.environ:
        return []
    card = subprocess.Popen([sys.executable, HERE / "card.py", os.environ["CARD"], folder, os.environ.get("PPM", "0")])
    time.sleep(0.5)
    return [subprocess.Popen([sys.executable, HERE / "reference.py", folder]), card]


def end(card):
    for one in card:
        one.terminate()
        one.wait(20)


def without_browser(folder, seconds):
    card = card_of(folder)
    try:
        time.sleep(seconds)
    finally:
        end(card)


def main():
    # So that everything it started ends too.
    signal.signal(signal.SIGTERM, lambda *_: sys.exit("stopped"))
    if sys.argv[1] == "judge":
        return say(pathlib.Path(sys.argv[2]))
    way, program, folder, seconds = sys.argv[1], sys.argv[2], pathlib.Path(sys.argv[3]).resolve(), int(sys.argv[4])
    loss = sys.argv[5] if len(sys.argv) > 5 else "0"
    folder.mkdir(parents=True)
    if way == "reference":
        return without_browser(folder, seconds)
    whip, whep, token = lab.free_port(), lab.free_port(), secrets.token_urlsafe(24)
    got, writing = threading.Event(), threading.Lock()

    class Page(http.server.BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def give(self, body, kind="application/json"):
            self.send_response(200)
            self.send_header("Content-Type", kind)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def do_GET(self):
            received = raw()
            name = urllib.parse.urlparse(self.path).path
            if name == "/time":
                return self.give(json.dumps({"received": received / 1e6, "answered": raw() / 1e6}).encode())
            if name == "/line":
                line = folder / "line.json"
                return self.give(line.read_bytes() if line.exists() else b"{}")
            files = {"/": "page.html", "/worklet.js": "worklet.js", "/decoder.js": "decoder.js", "/player.mjs": "player.mjs"}
            if name in files:
                kind = "text/html" if name == "/" else "text/javascript"
                return self.give((HERE / files[name]).read_bytes(), kind)
            self.send_error(404)

        def do_POST(self):
            body = self.rfile.read(int(self.headers["Content-Length"]))
            if self.path == "/state":
                with writing, open(folder / "state.jsonl", "ab") as state:
                    state.write(body + b"\n")
                return self.give(b"{}")
            (folder / "page.json").write_bytes(body)
            self.give(b"{}")
            got.set()

        def log_message(self, *_):
            pass

    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Page)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    settings = {"way": way, "seconds": seconds, "token": token, "whep": f"http://127.0.0.1:{whep}/whep",
                "target": int(os.environ.get("TARGET", "200")), "quiet": "QUIET" in os.environ,
                "hint": json.loads(os.environ.get("HINT", '"playback"'))}
    if loss != "0":
        # One for each connection, with the same dice, so each way loses by the same rule.
        relays = {one: lab.Relay(whep, float(loss.rstrip("b")), loss.endswith("b")) for one in ("own", "buffer")}
        for relay in relays.values():
            relay.start()
        settings["relays"] = {one: relay.port for one, relay in relays.items()}
    environment = {**os.environ, "WEBRTC_LAB_FOLDER": str(folder), "WEBRTC_LAB_SECONDS": str(seconds + 60),
                   "WEBRTC_LAB_LISTEN": "127.0.0.1", "WEBRTC_LAB_WHIP": str(whip), "WEBRTC_LAB_WHEP": str(whep),
                   "WEBRTC_LAB_TOKEN": token, "WEBRTC_LAB_CHIRPS": "1"}
    engine = subprocess.Popen([program, "--ignored", "--exact", "serves_the_lab"], env=environment,
                              stdout=open(folder / "engine.log", "w"), stderr=subprocess.STDOUT)
    card = card_of(folder)
    profile, browser, used = tempfile.mkdtemp(prefix="webrtc-sync-"), None, None
    try:
        while not (folder / "ready").exists():
            if engine.poll() is not None:
                raise SystemExit("the engine did not start")
            time.sleep(0.05)
        url = f"http://127.0.0.1:{server.server_port}/#{urllib.parse.quote(json.dumps(settings))}"
        browser = subprocess.Popen(["nice", "-n", os.environ.get("NICE", "19"), os.environ.get("CHROMIUM", "chromium"), "--headless=new", f"--user-data-dir={profile}", "--no-first-run",
                                    "--disable-gpu", "--autoplay-policy=no-user-gesture-required",
                                    *([] if "SANDBOX" in os.environ else ["--no-sandbox"]), url],
                                   stdout=open(folder / "chromium.log", "w"), stderr=subprocess.STDOUT)
        time.sleep(5)
        before, since = cpu_seconds(browser.pid), time.monotonic()
        got.wait(max(1, seconds - 6))  # Earlier only if the page gave up.
        used = (cpu_seconds(browser.pid) - before) / (time.monotonic() - since)
        finished = got.wait(60)
    finally:
        (folder / "stop").touch()
        if browser:
            browser.terminate()
            browser.wait(20)
        engine.wait(60)
        end(card)
        server.shutdown()
        shutil.rmtree(profile, ignore_errors=True)
    if not finished:
        raise SystemExit("the page did not report")
    (folder / "cpu.json").write_text(json.dumps(round(used * 100, 1)))


def say(folder):
    """Afterwards, as it is work, and would disturb the next run."""
    if not (folder / "page.json").exists():
        result = heard(folder, None, [])
        (folder / "result.json").write_text(json.dumps(result, indent=1))
        return print(json.dumps(result))
    page = json.loads((folder / "page.json").read_text())
    if "error" in page:
        raise SystemExit(page["error"])
    result = {"browser_says": {way: judge(page, one) for way, one in page["ways"].items()}}
    if (folder / "card.json").exists():
        result |= heard(folder, page["line"], page["ways"])
    result["cpu_percent_of_one_core"] = json.loads((folder / "cpu.json").read_text())
    (folder / "result.json").write_text(json.dumps(result, indent=1))
    print(json.dumps(result))


# Frames of the card in a second, and of a chirp.
NOMINAL = int(os.environ.get("CARD_RATE", "48000"))
CHIRP = NOMINAL // 50
SHAPE = [math.sin(math.tau * (500 * t + 7500 / 0.02 * t * t / 2)) * math.sin(math.pi * i / CHIRP)
         for i, t in ((i, i / NOMINAL) for i in range(CHIRP))]


# So much of a chirp must be there for its place to count.
WHOLE = 0.6
POWER = sum(one * one for one in SHAPE)


def chirps(sound, first_middle, step):
    """The place of the chirp near each expected place, or None, and how much of it is there: 1 is all."""
    match = lambda at: sum(map(operator.mul, sound[at:at + CHIRP], SHAPE))
    middle = first_middle
    while middle + NOMINAL // 2 + 1000 < len(sound):
        first = max(0, int(middle) - NOMINAL // 2)
        part = sound[first:int(middle) + NOMINAL // 2]
        best, whole = None, 0
        if max(max(part), -min(part)) > 3000:
            peak = first + max(range(len(part)), key=lambda at: abs(part[at]))
            best = max(range(max(0, peak - 1000), min(peak + 100, len(sound) - CHIRP)), key=match)
            whole = match(best) / POWER / 16000
        yield middle, best, whole
        middle += step


def spread(errors):
    """How steady, apart from a fixed offset, which could be corrected."""
    if not errors:
        return {"error": "no chirp"}
    middle = statistics.median(errors)
    share = lambda all, limit: round(100 * sum(abs(one) <= limit for one in all) / len(all), 1)
    part = lambda all: round(sorted(map(abs, all))[int(0.95 * (len(all) - 1))], 2)
    steady = [one - middle for one in errors]
    return {"chirps": len(errors), "median_ms": round(middle, 2), "p95_abs_ms": part(errors),
            "worst_abs_ms": round(max(map(abs, errors)), 2), "within_5_15_ms_percent": [share(errors, 5), share(errors, 15)],
            "steady_p95_ms": part(steady), "steady_worst_ms": round(max(map(abs, steady)), 2),
            "steady_within_1_5_15_ms_percent": [share(steady, 1), share(steady, 5), share(steady, 15)]}


def drift(settled):
    """The last minute against the first one."""
    good = [(second, error) for second, error, unsure, whole in settled if error is not None and not unsure and whole >= WHOLE]
    if not good or good[-1][0] - good[0][0] < 120:
        return None
    first = [error for second, error in good if second < good[0][0] + 60]
    last = [error for second, error in good if second > good[-1][0] - 60]
    return round(statistics.median(last) - statistics.median(first), 2)


def heard(folder, line, ways):
    """Each chirp in the sound that the card played, against the time at which it was due. Without a
    line, only the reference is judged: the error of this measurement."""
    card = json.loads((folder / "card.json").read_text())
    start, rate = card["start_ns"], card["rate"]
    load = lambda name: array.array("h", (folder / name).read_bytes())
    at = lambda place: start + place / rate * 1e9
    # The reference has one chirp every second of the card, however late it began.
    sound = load("reference.raw")
    begin = next((place for place, one in enumerate(sound) if abs(one) > 3000), None)
    if begin is None:
        return {"error": "no reference"}
    places = [best for _, best, _ in chirps(sound, begin + 2 * NOMINAL, NOMINAL)]
    slips = [(before, after) for before, after in zip(places, places[1:])
             if None in (before, after) or abs(after - before - NOMINAL) > NOMINAL // 2000]
    unsure = lambda place: any((before or 0) <= place <= (after or math.inf) for before, after in slips)
    # What the sound server said about the same chirps.
    said = json.loads((folder / "reference.json").read_text())
    offsets = [(now - played * 1e9, now) for now, played, _ in said]
    wrong = []
    for place in filter(None, places[3:]):
        # Chirp n is heard when n seconds were played.
        near, now = min(offsets, key=lambda one: abs(one[1] - at(place)))
        error = (near - at(place)) / 1e6 % 1000
        wrong.append(error - 1000 if error > 500 else error)
    witness = json.loads((folder / "witness.json").read_text())
    result = {"reference": {"chirps": len(places), "slips": len(slips),
                            "largest_step_frames": max((abs(b - a - NOMINAL) for a, b in zip(places, places[1:]) if a and b), default=None),
                            "server_said_too_late_by": spread(wrong)},
              "reader": {"over_5_ms_late": len(card["late"]), "worst_late_ms": round(max((ms for _, ms in card["late"]), default=0), 1),
                         "empty_while_playing": sum(places[0] < block * NOMINAL // 1000 for block in card["empty"]) if places[0] else None},
              "witness": {"over_4_ms": len(witness["late"]), "worst_ms": round(max((ms for _, ms in witness["late"]), default=0), 1),
                          "slow_work": len(witness["slow"])}}
    for way in ways:
        due = line["due_ns"] - line["first"] / 48e3 * 1e9
        second = max(0, math.ceil((start - due) / 1e9))
        sound = load("left.raw" if way == "own" else "right.raw")
        # Of a chirp with a piece cut out, the place cannot be told: the rest fits best somewhere else.
        found = [[second + n, None if best is None else (best - middle) / rate * 1000, unsure(best or middle), round(whole, 2)]
                 for n, (middle, best, whole) in enumerate(chirps(sound, (due + second * 1e9 - start) / 1e9 * rate, rate))]
        (folder / f"heard-{way}.json").write_text(json.dumps(found))
        while found and found[0][1] is None:
            found.pop(0)
        # The first ten seconds are the start, which is reported by itself.
        settled = found[10:]
        result[way] = {"start_ms": [error and round(error, 1) for _, error, *_ in found[:10]],
                       "cannot_tell": sum(unsure for _, _, unsure, _ in settled),
                       "missing": sum(error is None and not unsure for _, error, unsure, _ in settled),
                       # When, how late the rest seems, and how much of the chirp a listener still hears.
                       "damaged": [[second, round(error, 1), whole] for second, error, unsure, whole in settled
                                   if error is not None and not unsure and whole < WHOLE],
                       "drift_ms": drift(settled),
                       **spread([error for _, error, unsure, whole in settled
                                 if error is not None and not unsure and whole >= WHOLE])}
    return result


def judge(page, way):
    if not way["chirps"]:
        return {"error": "no chirp", "notes": page["notes"][:5]}
    line, outputs, errors = page["line"], page["outputs"], []
    # Of frame 0: a chirp begins at every whole second of the frames.
    due = line["due_ns"] / 1e6 - line["first"] / 48
    for place, *_ in way["chirps"]:
        # The nearest thing that the browser said about its output.
        near = min(outputs, key=lambda one: abs(one[0] - place))
        heard = near[1] + (place - near[0]) / 48
        since = (heard - due) % 1000
        errors.append(since - 1000 if since > 500 else since)
    errors = errors[2:]
    centre = statistics.median(errors)
    ordered = sorted(abs(one) for one in errors)
    share = lambda limit: round(100 * sum(one <= limit for one in ordered) / len(ordered), 1)
    clocks = [(upper - lower) / 2 for _, lower, upper in page["clocks"][20:]]
    return {"chirps": len(errors), "median_ms": round(centre, 2),
            "p95_abs_ms": round(ordered[int(0.95 * (len(ordered) - 1))], 2), "worst_abs_ms": round(ordered[-1], 2),
            "within_5_ms_percent": share(5), "within_15_ms_percent": share(15),
            "spread_ms": [round(min(errors), 2), round(max(errors), 2)],
            "clock_error_ms": round(max(clocks, default=0), 2), "state": way.get("state"), "decoder": way.get("decoder"), "notes": page["notes"][:5],
            "output_latency_ms": round(1000 * outputs[-1][2], 1),
            "base_latency_ms": page.get("base_latency") and round(1000 * page["base_latency"], 1)}


main()
