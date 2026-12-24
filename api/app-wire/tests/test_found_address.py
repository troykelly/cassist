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
MOST_ADDRESSES = 8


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
        for example in json.loads(FILE.read_text())["lists"]:
            with self.subTest(example["name"]):
                names = {told["id"]: told["name"] for told in example["announcements"]}
                listed = [
                    {
                        "id": key,
                        "name": name,
                        "sameName": list(names.values()).count(name) > 1,
                        "address": None,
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
        if not good:
            self.assertEqual("date and time" in expected["says"], bool(fits))
        # With more than one, the first to answer counts, and an example cannot tell which.
        self.assertLessEqual(len(good), 1)
        self.assertEqual(expected["shown"], good[0] if good else None)
        self.assertEqual(expected["applicationBytesSent"], 0)
        if "connections" in expected:
            self.assertEqual(expected["connections"], len(tried))
        if "connectionsAtMost" in expected:
            self.assertGreater(len(tried), MOST_ADDRESSES)
            self.assertEqual(expected["connectionsAtMost"], MOST_ADDRESSES)
        handoff = example.get("handoff")
        self.assertEqual("grantSentTo" in expected, handoff is not None)
        if handoff:
            same = handoff["key"] == key
            to = handoff["origin"].removeprefix("https://") if same else None
            self.assertEqual(expected["grantSentTo"], to)


if __name__ == "__main__":
    unittest.main()
