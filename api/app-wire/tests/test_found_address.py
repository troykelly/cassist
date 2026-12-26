# SPDX-License-Identifier: Apache-2.0
"""The shared examples say what the rule in api/v1/README.md says."""

import ipaddress
import json
import unittest
from pathlib import Path

FILE = Path(__file__).parents[1] / "found-address.examples.json"
HOME = [
    ipaddress.ip_network(net)
    for net in ("10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16", "fc00::/7")
]
MOST_CONNECTIONS = 8
MOST_AT_ONCE = 4
NO_ANSWER = "this Cassist did not answer"
NOT_ALLOWED = "Cassist could not be reached at an address that this device may try"
CLOCK = (
    "the date and time of this device or of the computer with Cassist may be wrong"
)
OTHER = "this code belongs to another Cassist"


def allowed(address, subnets):
    ip = ipaddress.ip_address(address)
    return any(ip in net for net in HOME) and any(
        ip in ipaddress.ip_network(net) for net in subnets
    )


def candidates(example):
    """Addresses with their ports, of announcements that all have the same id."""
    found = {}
    for told in example["announcements"]:
        for address in told["addresses"]:
            if allowed(address, example["subnets"]):
                host = f"[{address}]" if ":" in address else address
                found[f"{host}:{told['port']}"] = address
    return found


def key_fits(server, address, key):
    return (
        server["answers"] == "handshake"
        and server["key"] == key
        and server["certificateFor"] == address
    )


class FoundAddress(unittest.TestCase):
    def test_examples(self):
        examples = json.loads(FILE.read_text())["examples"]
        self.assertEqual(len({e["name"] for e in examples}), len(examples))
        for example in examples:
            with self.subTest(example["name"]):
                self.check(example)

    def test_lists(self):
        data = json.loads(FILE.read_text())
        for example in data["lists"]:
            with self.subTest(example["name"]):
                names = {told["id"]: told["name"] for told in example["announcements"] if told["id"] in data["keys"]}
                kept = example.get("pairedNames", {})
                names = {key: kept.get(key, name) for key, name in names.items()}
                listed = [
                    {
                        "id": key,
                        "name": name,
                        "sameName": list(names.values()).count(name) > 1,
                        "address": None,
                        "own": key in example.get("pairedKeys", []),
                    }
                    for key, name in names.items()
                ]
                self.assertEqual(listed, example["expected"])

    def check(self, example):
        expected = example["expected"]
        (key,) = {told["id"] for told in example["announcements"]}
        tried = candidates(example)
        servers = {server["address"]: server for server in example["network"]}
        fits = [
            at
            for at, address in tried.items()
            if at in servers and key_fits(servers[at], address, key)
        ]
        good = [at for at in fits if servers[at].get("datesFit", True)]
        # With more than one, the first to answer counts, and an example cannot tell which.
        self.assertLessEqual(len(good), 1)
        wanted = {
            "shown": good[0] if good else None,
            "applicationBytesSent": 0,
            "stored": False,
        }
        if good:
            wanted["link"] = key in example.get("pairedKeys", [])
            wanted["warning"] = not wanted["link"]
        else:
            silent = NO_ANSWER if tried else NOT_ALLOWED
            wanted["says"] = CLOCK if fits else silent
        if handoff := example.get("handoff"):
            same = handoff["key"] == key
            to = handoff["origin"].removeprefix("https://") if same else None
            wanted["grantSentTo"] = to
            if not same:
                wanted["says"] = OTHER
        if "connections" in expected:
            wanted["connections"] = min(len(tried), MOST_CONNECTIONS)
        if "atTheSameTimeAtMost" in expected:
            wanted["atTheSameTimeAtMost"] = MOST_AT_ONCE
        self.assertEqual(expected, wanted)


if __name__ == "__main__":
    unittest.main()
