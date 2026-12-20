"""Synthetic resolver output tests; no uv, pip, network or HA imports."""

import unittest

from normalize_selection import PYRIC_SHA, normalize


DIGEST = "a" * 64
PYRIC = "/tmp/reviewed/PyRIC-0.1.6.3-py2.py3-none-any.whl"
PYRIC_DIRECT = f"pyric @ file://{PYRIC}"


def closure(*roots):
    return "\n".join(f"{root} \\\n    --hash=sha256:{DIGEST}" for root in roots)


CORE = ("asn1crypto==1.5.1", "cryptography==50.0.2", "h11==0.16.0", "idna==3.22",
        "wsproto==1.3.2", "homeassistant==2026.12.2", "ruff==0.17.5")


class NormalizeSelectionTest(unittest.TestCase):
    def test_core_requires_every_original_root(self):
        text = f"{closure(*CORE)}\n{PYRIC_DIRECT}"
        self.assertEqual(len(normalize(text, PYRIC, "", "")[1]), len(CORE) + 1)
        for root in CORE:
            with self.subTest(root=root), self.assertRaisesRegex(ValueError, "required root"):
                partial = closure(*(entry for entry in CORE if entry != root))
                normalize(f"{partial}\n{PYRIC_DIRECT}", PYRIC, "", "")

    def test_rejects_changed_client_version(self):
        for version in ("50.0.1", "50.0.3"):
            with self.subTest(version=version), self.assertRaisesRegex(ValueError, "required root"):
                changed = closure(*CORE).replace("50.0.2", version)
                normalize(f"{changed}\n{PYRIC_DIRECT}", PYRIC, "", "")

    def test_pyric_requires_exact_direct_wheel(self):
        base = closure(*CORE)
        for suffix in ("", f" --hash=sha256:{PYRIC_SHA}"):
            with self.subTest(suffix=suffix):
                _, selected = normalize(f"{base}\n{PYRIC_DIRECT}{suffix}", PYRIC, "", "")
                self.assertEqual(selected["pyric"], ["0.1.6.3", [PYRIC_SHA]])
        for replacement in ("", f"{PYRIC_DIRECT}.other", f"{PYRIC_DIRECT} --hash=sha256:{DIGEST}",
                            f"pyric==0.1.6.3 --hash=sha256:{PYRIC_SHA}"):
            with self.subTest(replacement=replacement), self.assertRaises(ValueError):
                normalize(f"{base}\n{replacement}", PYRIC, "", "")

    def test_plugin_direct_wheel_hash_is_exact(self):
        local = "/tmp/reviewed/mock_open-1.4.0-py3-none-any.whl"
        base = closure(*CORE[:-3], "wsproto==1.3.2", "homeassistant==2026.10.4",
                       "pytest-homeassistant-custom-component==0.13.375").replace("50.0.2", "50.0.1")
        base = f"{base}\n{PYRIC_DIRECT}"
        direct = f"mock-open @ file://{local}"
        for suffix in ("", f" --hash=sha256:{DIGEST}"):
            with self.subTest(suffix=suffix):
                _, selected = normalize(f"{base}\n{direct}{suffix}", PYRIC, local, DIGEST)
                self.assertEqual(selected["mock-open"], ["1.4.0", [DIGEST]])
        with self.assertRaisesRegex(ValueError, "required root"):
            normalize(base, PYRIC, local, DIGEST)
        with self.assertRaisesRegex(ValueError, "local wheel hash"):
            normalize(f"{base}\n{direct} --hash=sha256:{'b' * 64}", PYRIC, local, DIGEST)
        with self.assertRaisesRegex(ValueError, "unsupported compiled requirement"):
            normalize(f"{base}\n{direct}.other", PYRIC, local, DIGEST)
        with self.assertRaisesRegex(ValueError, "unsupported compiled requirement"):
            normalize(f"{closure(*CORE)}\n{PYRIC_DIRECT}\n{direct}", PYRIC, "", "")


if __name__ == "__main__":
    unittest.main()
