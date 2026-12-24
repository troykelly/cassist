"""Each outcome has its own text, and every text comes from strings.json."""

import json
import re
import struct
import unittest
import zlib
import zoneinfo
from pathlib import Path
from types import SimpleNamespace

from homeassistant.util import dt as dt_util
from packaging.requirements import Requirement

from custom_components.cassist import errors
from custom_components.cassist._words import ADD, PAIRED, moment, note_check, place
from custom_components.cassist.const import GUIDE

HERE = Path(__file__).parents[1]
STRINGS = json.loads((HERE / "strings.json").read_text(encoding="utf-8"))
COMMON = {"common::state::yes": "Yes", "common::state::no": "No"}
ROUTER = json.loads((HERE.parents[1] / "api/router/operations.json").read_text(encoding="utf-8"))
MESSAGES = {key: value["message"] for key, value in STRINGS["exceptions"].items()}


def every_text(value, path=""):
    if isinstance(value, dict):
        for key, one in value.items():
            yield from every_text(one, f"{path}/{key}")
    else:
        yield path, value


class TextsTest(unittest.TestCase):
    def assert_error(self, failure, key):
        self.assertEqual(failure.translation_domain, "cassist")
        self.assertEqual(failure.translation_key, key)
        self.assertEqual(failure.args, (key,))
        names = set(re.findall(r"{(\w+)}", MESSAGES[key]))
        self.assertEqual(set(failure.translation_placeholders or {}), names)

    def test_what_the_router_refuses(self):
        for code in (*ROUTER["errors"], "lost", "not_sent", "a_word_from_the_future"):
            with self.subTest(code=code):
                self.assert_error(errors.refusal_error(code), errors.refusal_error(code).translation_key)
        # What may have happened after all is never called "not done".
        for code in ("lost", "outcome_unknown", "deadline_exceeded", "unavailable"):
            failure = errors.refusal_error(code)
            self.assert_error(failure, "not_sure")
            self.assertNotIn("Not done", MESSAGES[failure.translation_key])

    def test_what_somebody_can_meet_at_home_has_words_of_its_own(self):
        """Only faults of ours, and words from the future, may ask for an update."""
        ours = {"invalid_request", "unknown_field", "request_id_reused", "cursor_expired", "unsupported_operation",
                "not_an_address", "address_never_allowed", "address_not_needed"}  # we never ask for the last three
        vague = {code for code in ROUTER["errors"] if errors.refusal_error(code).translation_key == "refused_unknown"}
        self.assertEqual(vague, ours)

    def test_no_text_is_without_a_use(self):
        """A key of an error is written somewhere in the program, and the other way round."""
        program = "\n".join(path.read_text(encoding="utf-8") for path in HERE.glob("*.py"))
        self.assertEqual([key for key in MESSAGES if f'"{key}"' not in program], [])

    def test_browse(self):
        for code, key in (
            ("not_found", "browse_gone"), ("cursor_expired", "browse_expired"),
            ("rate_limited", "browse_busy"), ("deadline_exceeded", "browse_slow"),
            ("unavailable", "browse_closed"), ("lost", "browse_closed"),
            ("invalid_request", "browse_closed"),
        ):
            with self.subTest(code=code):
                self.assert_error(errors.browse_error(code), key)

    def test_skips_have_texts(self):
        reasons = STRINGS["entity"]["media_player"]["room"]["state_attributes"]["last_skipped_reason"]["state"]
        names = (
            "not_found", "path_refused", "permission_denied", "not_a_regular_file",
            "unsupported_type", "decoder_failed", "library_io", "decoder_unavailable",
            "output_unavailable", "output_failed", "unsupported_kernel", "internal", "a_name_from_the_future",
        )
        self.assertEqual({errors.skip_reason(name) for name in names}, set(reasons))

    def test_nobody_needs_a_command(self):
        """Pairing goes by the web page of Cassist, from the first text to the last repair."""
        for path, text in every_text(STRINGS):
            with self.subTest(path):
                self.assertNotRegex(text, r"(?i)terminal|_command\b|cassist-engine|music computer|\brun\b")
                self.assertNotRegex(text, r"(?i)\bengine\b|safe\b")

    def test_whoever_is_sent_to_the_web_page_is_told_of_the_warning(self):
        """Always the whole sentence, and with the address wherever Home Assistant knows one."""
        long = "Your browser will probably warn you, because it cannot check that this is really your Cassist. Continue"
        short = "If your browser warns you, continue"
        only = " only if you are at home, trust the people in your network, and the address is exactly "
        ask = "do not continue: ask the person who installed Cassist. "
        known = "{address}. If not, " + ask
        unknown = "the one that Cassist showed after the installation. If you do not have that address, " + ask
        look = "To continue, look for “Advanced” or “Show Details”, then “Proceed”, “Continue” or “visit this website”."
        sent = {path: text for path, text in every_text(STRINGS) if "**Paired devices**" in text}
        self.assertEqual(len(sent), 10)
        for path, text in sent.items():
            with self.subTest(path):
                # A repair is kept, also over a restart, and another device can answer there later.
                is_brief = path.startswith("/issues/")
                self.assertFalse(is_brief and re.search(r"{page}|{address}", text))
                begin = short if is_brief else long
                self.assertEqual((text.count(long), text.count(short)), (not is_brief, is_brief))
                self.assertIn(
                    begin + only + (known if "{page}" in text else unknown) + ("[How to go on]({guide})" if is_brief else look), text)
                self.assertFalse("remove" in text.lower() and "Leave" not in text and "issues" in path)
                # The warning comes when the page opens, so it stands before that.
                steps = min((text.find(one) for one in ("\n1. ", "Open {page}") if one in text), default=len(text))
                self.assertTrue("step/user" in path or text.index(begin) < steps)
                if "{when}" in text:
                    self.assertIn("If the time is not known, or several entries fit, remove none", text)

    def test_the_link_leads_to_a_place_in_the_guide(self):
        page, _, place_there = GUIDE.partition("#")
        manifest = json.loads((HERE / "manifest.json").read_text(encoding="utf-8"))
        self.assertEqual(page, manifest["documentation"])
        guide = (HERE.parents[1] / "docs/home-assistant.md").read_text(encoding="utf-8")
        places = [line.lstrip("# ").lower().replace(" ", "-") for line in guide.splitlines() if line.startswith("#")]
        self.assertEqual(places.count(place_there), 1)

    def test_a_time_is_never_guessed(self):
        self.assertEqual(moment(None), {"when": "at a time that Home Assistant does not know"})
        before = dt_util.get_default_time_zone()
        self.addCleanup(dt_util.set_default_time_zone, before)
        for zone, shown in (("Europe/Berlin", "on 24 December 2026 at 15:05"), ("Pacific/Auckland", "on 25 December 2026 at 03:05")):
            dt_util.set_default_time_zone(zoneinfo.ZoneInfo(zone))
            self.assertEqual(moment(1_798_121_100), {"when": shown})

    def test_a_link_leads_only_to_the_address(self):
        """And only while the lasting key was proven there last."""
        hass, address = SimpleNamespace(data={}), "https://192.168.77.20:8443"
        for ours, linked in ((None, False), (True, True), (False, False), (True, True), (None, False)):
            note_check(hass, None, "pin", address, ours)
            with self.subTest(ours=ours):
                self.assertEqual(place(hass, "pin", address, ADD), {
                    "page": "[Cassist's web page](https://192.168.77.20:8443/#add-home-assistant)", "address": address,
                } if linked else {
                    "page": "Cassist's web page", "address": "the one that Cassist showed after the installation"})
        note_check(hass, None, "pin", address, True)
        for pin, other in (("other", address), ("pin", "https://192.168.77.21:8443"), ("", "")):
            self.assertEqual(place(hass, pin, other, PAIRED)["page"], "Cassist's web page")

    def test_english_equals_the_source(self):
        def resolve(value):
            if isinstance(value, dict):
                return {key: resolve(item) for key, item in value.items()}
            if match := re.fullmatch(r"\[%key:(.+)%\]", value):
                if match[1] in COMMON:
                    return COMMON[match[1]]
                found = STRINGS
                for part in match[1].removeprefix("component::cassist::").split("::"):
                    found = found[part]
                return found
            return value

        english = json.loads((HERE / "translations/en.json").read_text(encoding="utf-8"))
        self.assertEqual(english, resolve(STRINGS))

    def test_manifest_promises(self):
        manifest = json.loads((HERE / "manifest.json").read_text(encoding="utf-8"))
        # Local, and pushed: the integration never polls and needs no cloud.
        self.assertEqual(manifest["iot_class"], "local_push")
        self.assertEqual(manifest["integration_type"], "device")
        self.assertEqual((manifest["domain"], manifest["config_flow"]), ("cassist", True))

    def test_the_release_can_read_the_version_of_the_pairing_file(self):
        text = (HERE / "storage.py").read_text(encoding="utf-8")
        self.assertRegex("\n".join(re.findall(r"^_VERSION\b.*$", text, re.MULTILINE)), r"\A_VERSION = [1-9][0-9]*\Z")

    def test_brand_images_are_what_home_assistant_asks_for(self):
        sizes = {}
        for path in (HERE / "brand").iterdir():
            data = path.read_bytes()
            head, at, kinds = data[:26], 8, []
            while at < len(data):  # every part is whole, and nothing follows the last
                size, kind = struct.unpack(">I4s", data[at:at + 8])
                end = at + 12 + size
                self.assertEqual(data[end - 4:end], struct.pack(">I", zlib.crc32(data[at + 4:end - 4])), path.name)
                kinds.append(kind)
                at = end
            self.assertEqual((kinds[0], kinds[-1], kinds.count(b"IEND")), (b"IHDR", b"IEND", 1), path.name)
            self.assertEqual((head[:8], head[12:16], head[25]), (b"\x89PNG\r\n\x1a\n", b"IHDR", 6), path.name)
            sizes[path.name] = struct.unpack(">II", head[16:24])
        self.assertEqual(sizes.keys(), {
            f"{dark}{name}{scale}.png" for dark in ("", "dark_") for name in ("icon", "logo") for scale in ("", "@2x")})
        for name, (width, height) in sizes.items():
            size = 512 if "@2x" in name else 256
            if "icon" in name:
                self.assertEqual((width, height), (size, size), name)
            else:
                self.assertTrue(size // 2 <= height <= size and width > height, name)

    def test_manifest_accepts_the_tested_dependencies(self):
        manifest = json.loads((HERE / "manifest.json").read_text(encoding="utf-8"))
        allowed = {item.name: item.specifier for item in map(Requirement, manifest["requirements"])}
        tested = {}
        for line in (HERE / "requirements-client.txt").read_text(encoding="ascii").splitlines():
            if "==" in line:
                name, version = line.split("==")
                tested[name] = version
        # Core brings cryptography itself.
        self.assertEqual(set(allowed), set(tested))
        for name, version in tested.items():
            self.assertIn(version, allowed[name])


if __name__ == "__main__":
    unittest.main()
