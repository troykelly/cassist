"""Each outcome has its own text, and every text comes from strings.json."""

import json
import re
import struct
import unittest
import zlib
from pathlib import Path

from packaging.requirements import Requirement

from custom_components.cassist import errors

HERE = Path(__file__).parents[1]
STRINGS = json.loads((HERE / "strings.json").read_text(encoding="utf-8"))
COMMON = {"common::state::yes": "Yes", "common::state::no": "No"}
ROUTER = json.loads((HERE.parents[1] / "api/router/operations.json").read_text(encoding="utf-8"))
MESSAGES = {key: value["message"] for key, value in STRINGS["exceptions"].items()}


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
