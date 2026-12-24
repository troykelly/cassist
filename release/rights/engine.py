# SPDX-License-Identifier: Apache-2.0
"""Offline, locked first-party Rust source dependency evidence; not release authorisation."""

import argparse
import hashlib
import io
import json
import os
from pathlib import Path, PurePosixPath
import re
import subprocess
import sys
import tarfile
import tempfile
import tomllib

from release.inventory.preflight import Invalid, decode, read_regular, require, sha

TARGETS = {
    "x86_64-unknown-linux-gnu": "engine-linux-amd64",
    "aarch64-unknown-linux-gnu": "engine-linux-arm64",
    "x86_64-apple-darwin": "engine-macos-amd64",
    "aarch64-apple-darwin": "engine-macos-arm64",
}
SOURCE = "registry+https://github.com/rust-lang/crates.io-index"
ROOT = "cassist-engine"
# The other packages of our own that the engine may use, and their folders. They are under its licence.
# Folders must be below engine/: require_clean looks for ignored files only there.
OWN = {"cassist-raw-ethernet": "engine/raw-ethernet"}
PRODUCTION_TARGETS = {
    "lib": ("cassist_engine", "engine/src/lib.rs"),
    "bin": (ROOT, "engine/src/main.rs"),
}
HEX = re.compile(r"[0-9a-f]{64}")
TREE = re.compile(r"(?P<indent>(?:\|   |    )*)(?P<branch>\|-- |`-- )?(?P<name>[A-Za-z0-9_-]+) "
                  r"v(?P<version>[0-9A-Za-z.+-]+)(?: \([^\n]*\))?\|(?P<features>[A-Za-z0-9_,./+-]*)")
HEADING = re.compile(r"(?P<indent>(?:\|   |    )*)\[build-dependencies\]")
CFG_TOKEN = re.compile(r'\s*([A-Za-z_][A-Za-z0-9_]*|"[^"\\]*"|[(),=])')
NOTICE_MARKERS = ("license", "licence", "copying", "notice", "unlicense", "copyright", "patent", "authors", "credits")
SELECTABLE = {"MIT", "Apache-2.0", "BSD-3-Clause", "ISC", "Unicode-3.0"}
# The other alternatives are preserved in notices, not added to SELECTABLE.
PNG_MIT_PINS = {
    "adler2@2.0.1": ("320119579fcad9c21884f5c4861d16174d0e06250625266f50fe6898340abefa",
                     "0BSD OR MIT OR Apache-2.0", "LICENSE-MIT"),
    "miniz_oxide@0.8.9": ("1fa76a2c86f704bdb222d66965fb3d63269ce38518b83cb0575fca855ebb6316",
                         "MIT OR Zlib OR Apache-2.0", "LICENSE-MIT.md"),
    "miniz_oxide@0.9.1": ("b63fbc4a50860e98e7b2aa7804ded1db5cbc3aff9193adaff57a6931bf7c4b4c",
                         "MIT OR Zlib OR Apache-2.0", "LICENSE-MIT.md"),
}
JPEG_MIT_PINS = {
    "zune-core@0.5.5": ("3514e5fd6f1c692bc739bae3db0800e91556c305919b06c4d757f69be1da4453",
                       "MIT OR Apache-2.0 OR Zlib", "LICENSE-MIT"),
    "zune-jpeg@0.5.17": ("6eb1cee40a2340f6da285a47e41ff72a40a3a62b23ded56a1612683014489165",
                        "MIT OR Apache-2.0 OR Zlib", "LICENSE-MIT"),
}
JPEG_BLOCKER = ("Borrowed stb code attribution and license provenance unresolved; packaged zune MIT selection "
                "does not clear source or binary redistribution. Resolve exact upstream revision, applicable terms "
                "and notices before redistribution.")
JPEG_BORROWED = {"src/bitstream.rs", "src/mcu.rs", "src/worker.rs"}
# Zlib and BSD-2-Clause are alternatives here. MIT is selected.
WEBRTC_MIT_PINS = {
    "bytemuck@1.25.2": ("95832e849adfb21180ccb6826a99da14e5d266ae5c2e668e1602cf234f153797",
                        "Zlib OR Apache-2.0 OR MIT", "LICENSE-MIT"),
    "safe_arch@0.7.4": ("96b02de82ddbe1b636e6170c21be622223aea188ef2e139be0a5b219ec215323",
                        "Zlib OR Apache-2.0 OR MIT", "LICENSE-MIT.md"),
    "zerocopy@0.8.66": ("cba8a86aee14fc8cc6c208af60854b3d4ab7185a9a369a12c648faa2716ff42a",
                        "BSD-2-Clause OR Apache-2.0 OR MIT", "LICENSE-MIT"),
}
# Zlib is the only text in this package and in its repository.
WIDE_ZLIB = ("wide@0.7.33", "0ce5da8ecb62bcd8ec8b7ea19f69a51275e91299be594ea5cc6ef7819e16cd03",
             "Zlib OR Apache-2.0 OR MIT", "LICENSE-ZLIB.md")
COMPOUND_SELECTIONS = {
    "Apache-2.0 AND ISC": {("Apache-2.0", "ISC")},
    "(MIT OR Apache-2.0) AND Unicode-3.0": {("MIT", "Unicode-3.0"), ("Apache-2.0", "Unicode-3.0")},
}
UNLICENSE_MIT = {  # exact archives that declare "Unlicense OR MIT"
    "jiff@1.1.1": "9d5393684dfd5427b4d4082e58d89fcbf1d7ed781ccb099fa4abd2274a77c2ec",
    "jiff-core@1.1.1": "b1f918f02a7e79250969f68b51dd20caaf737427f9d48d66067690338cbce62c",
    "memchr@2.8.4": "4566d79b1fa17cb1520b5ec00f8d8865b2121b8e2e27a6ebbac504f45d86eb36",
}
ASN_IMPL = "asn1-rs-impl@0.2.0"
ASN_IMPL_SHA256 = "7b18050c2cd6fe86c3a76584ef5e0baf286d038cda203eb6223df2cc413565f7"
ASN_IMPL_VCS = "a20e5f7319c896737ad0f2557037817b91ad854f"
ASN_IMPL_REPO = "https://github.com/rusticata/asn1-rs.git"
ASN_IMPL_SOURCE = {
    "Cargo.toml.orig": "f4d839a0543fac286eb3be3b6c56cb75bb5910f3cb8a98f44a448ff36a8e50ec",
    "src/lib.rs": "c052170f4c8f719ef07a722a1961c0e52423e28951ddbdf3700d7329bb79a277",
    "tests/test_oid.rs": "0a4ed684b2c503315955b28d0587cf27ee7ed07e860f598960a99ee0415684d8",
}
ASN_IMPL_TEXTS = {
    "LICENSE-APACHE": "a60eea817514531668d7e00765731449fe14d059d3249e0bc93b36de45f759f2",
    "LICENSE-MIT": "a5c61b93b6ee1d104af9920cf020ff3c7efe818e31fe562c72261847a728f513",
}
# Texts that a package needs and does not carry. Each belongs to one exact archive and to the source
# revision that it names. Per text: file below upstream/, SHA-256, repository, revision, path there.
ADDED_TEXTS = {
    "crypto-bigint@0.7.12": {
        "archive": "c20ddcb723ddbfd26159cd407e040dcfd3b07b1021a0d9548a8a63d3bdd47ddd",
        "vcs": {"git": {"sha1": "4be8c5cefdc81d1c59bb74cc688056d4201929e9"}, "path_in_vcs": ""},
        "reason": "Its squaring is a translation from jedi-pairing.",
        "texts": {
            "LICENSE-jedi-pairing": ("jedi-pairing/LICENSE",
                "6533c62368f0a153b49dc861acfd3fd114b844ade2c655e735678e43953b5ac3",
                "https://github.com/ucbrise/jedi-pairing", "c4bf151b8d2b560973cb3805f9b5f4a144597f7e", "LICENSE.txt"),
        }},
    "crypto-primes@0.7.2": {
        "archive": "3633a51a39c69ebbaa4feaa694bd83d241e4093901c84a0963b19d9bb3f0cf8f",
        "vcs": {"git": {"sha1": "46a94adf4fabc7ddebb1d3275ab5205b4ec3673f"}, "path_in_vcs": ""},
        "reason": "src/hazmat/gcd.rs comes from uutils, src/hazmat/libm.rs from libm.",
        "texts": {
            "LICENSE-libm": ("rust-std-1.100.0/libm",
                "3823dda7cf046602f4b4e77ec8e227863dc4736037cc85bb33d9f19febe16bb7",
                "https://github.com/rust-lang/compiler-builtins", "a4c748f72a1dce652cc3e41c3a8425731bd1519a", "libm/LICENSE.txt"),
            "LICENSE-uutils": ("uutils/LICENSE",
                "29953405eaa3dcc41c37d1621d55b6a47eee93e05613e439e73295029740b10c",
                "https://github.com/uutils/coreutils", "31087e821dc81dfbe4ed97980ae1faa19cbb3250", "LICENSE"),
            "log2.rs-lines-1-11": ("crypto-primes-0.7.2/log2.rs-lines-1-11",
                "7c7c66bfcef7789a2c743ed6208e460c361e8ccc56609a24efe69b330849c90a",
                "https://github.com/rust-lang/compiler-builtins", "a4c748f72a1dce652cc3e41c3a8425731bd1519a", "libm/src/math/log2.rs"),
        }},
    "der@0.8.3": {
        "archive": "6a996a108feb8b427a6e12fcf6af4aa83409b79d72c15337d7741368131ee004",
        "vcs": {"git": {"sha1": "ea3b305a38f96c03b49a54c9ec54ef2a2ca04629"}, "path_in_vcs": "der"},
        "reason": "src/datetime.rs comes from humantime.",
        "texts": {
            "LICENSE-humantime": ("humantime/LICENSE-MIT",
                "f6deca8261a8f4a3403dc74c725c46051157fd36c27cd4b100277eb1f303ad11",
                "https://github.com/tailhook/humantime", "c600fff7dbb8c513ced7fc1a4655c9881ef476f8", "LICENSE-MIT"),
        }},
    "is@0.12.1": {
        "archive": "04258fe9dc0a6452010c36db2fd2bb63ab98554aaaac46bd9daa3696ccbfbc00",
        "vcs": {"git": {"sha1": "6b996d994df0f333c943e77fba2cc35ee484cabe"}, "path_in_vcs": "crates/is"},
        "reason": "The package has no licence file.",
        "texts": {
            "LICENSE-MIT": ("str0m-repository/LICENSE-MIT",
                "5b460f37be48ac4cf2181596181cc6cae432fc2caae05944873f380730829a4b",
                "https://github.com/algesten/str0m", "6b996d994df0f333c943e77fba2cc35ee484cabe", "LICENSE-MIT.txt"),
        }},
    "ropus@0.14.0": {
        "archive": "fa776f60b349773df5eb7f167ac6b2549d6e965a925e0335bc47e95a5b2b5ffd",
        "vcs": {"git": {"sha1": "5fd6b02e9880cbc7f7097bb2b4cd3b2154225c54"}, "path_in_vcs": "ropus"},
        "reason": "A port of Opus. Neither its LICENSE nor that of Opus names these three holders of single files.",
        "texts": {
            "mapping_matrix.c-lines-1-26": ("ropus-0.14.0/mapping_matrix.c-lines-1-26",
                "18501522920a174ddbcf28f4204a9e1c437f43d66ee64706030508ef278b22f9",
                "https://github.com/xiph/opus", "788cc89ce4f2c42025d8c70ec1b4457dc89cd50f", "src/mapping_matrix.c"),
            "LPC_fit.c-lines-1-26": ("ropus-0.14.0/LPC_fit.c-lines-1-26",
                "d01bd1035964c2c70e11fcf56f7dc028c64174b5bd9dc3870c6cdd2fedfeb0da",
                "https://github.com/xiph/opus", "788cc89ce4f2c42025d8c70ec1b4457dc89cd50f", "silk/LPC_fit.c"),
            "opus.c-lines-1-27": ("ropus-0.14.0/opus.c-lines-1-27",
                "397d7a719277d56e00afda22aa73fb0f96b1a6ca77b79359ceed89b99f5a0879",
                "https://github.com/xiph/opus", "788cc89ce4f2c42025d8c70ec1b4457dc89cd50f", "src/opus.c"),
        }},
    "jiff@1.1.1": {
        "archive": "9d5393684dfd5427b4d4082e58d89fcbf1d7ed781ccb099fa4abd2274a77c2ec",
        "vcs": {"git": {"sha1": "eaac039b8afb99d2a774661e63bc4ffac53f27a4"}, "path_in_vcs": "crates/jiff"},
        "reason": "src/util/libm.rs comes from libm. Rounding in src/span.rs follows temporal-polyfill.",
        "texts": {
            "LICENSE-libm": ("rust-std-1.100.0/libm",
                "3823dda7cf046602f4b4e77ec8e227863dc4736037cc85bb33d9f19febe16bb7",
                "https://github.com/rust-lang/compiler-builtins", "a4c748f72a1dce652cc3e41c3a8425731bd1519a", "libm/LICENSE.txt"),
            "LICENSE-temporal-polyfill": ("temporal-polyfill/LICENSE",
                "cfc9b4163a202ffe37c834e7d63bd455f78809868549457da5f0db75f3f2c98e",
                "https://github.com/fullcalendar/temporal-polyfill", "bc1baf3875392ecd8522d40e7eecb55fa582808c", "LICENSE"),
        }},
    "jiff-core@1.1.1": {
        "archive": "b1f918f02a7e79250969f68b51dd20caaf737427f9d48d66067690338cbce62c",
        "vcs": {"git": {"sha1": "eaac039b8afb99d2a774661e63bc4ffac53f27a4"}, "path_in_vcs": "crates/jiff-core"},
        "reason": "src/civil/date.rs has two functions of Neri and Schneider. The package names their file, not its terms.",
        "texts": {
            "LICENSE-Neri-Schneider": ("neri-schneider/MIT.txt",
                "da21aa64600bb02dc0f44871042cc5c0f6855dba659997dea98edfe266697553",
                "https://github.com/cassioneri/eaf", "684d3cc32d14eee371d0abe4f683d6d6a49ed5c1", "LICENSES/MIT.txt"),
            "neri_schneider.hpp-lines-1-3": ("neri-schneider/neri_schneider.hpp-lines-1-3",
                "5c41979b95b0faaf6e11224319b2069bb9aae46fafb4e802f38526cf104949f0",
                "https://github.com/cassioneri/eaf", "684d3cc32d14eee371d0abe4f683d6d6a49ed5c1", "algorithms/neri_schneider.hpp"),
        }},
    "rsa@0.10.0": {
        "archive": "23e77fd77e0dea28b3011fd62d15445b7de7959333b0276d930e03be0f755699",
        "vcs": {"git": {"sha1": "48270237f4cd9c75ed511f1079518369f2213892"}, "path_in_vcs": ""},
        "reason": "Parts are a port of crypto/rsa of Go. The package does not say so.",
        "texts": {
            "LICENSE-Go": ("go/LICENSE",
                "2d36597f7117c38b006835ae7f537487207d8ec407aa9d9980794b2030cbc067",
                "https://github.com/golang/go", "05e77d41914d247a1e7caf37d7125ccaa5a53505", "LICENSE"),
        }},
    "sctp-proto@0.10.9": {
        "archive": "6f052184dccaad4d50eaf4f748a9c732da07a9adbdce584128747fe588009622",
        "vcs": {"git": {"sha1": "2f930d1071622adce51c592a71c010eb6c619231"}, "path_in_vcs": ""},
        "reason": "It comes from webrtc-rs, a rewrite of Pion.",
        "texts": {
            "LICENSE-Pion": ("pion-sctp/LICENSE",
                "83e4dd21429a91fb7cea67a476032a9641425e5355df2e0f589a738b6ec9fd2c",
                "https://github.com/pion/sctp", "v1.7.12", "LICENSE"),
        }},
    "str0m@0.26.0": {
        "archive": "83d8ae460e1e5b327b60abc80ac8ef9c97f0ed8148d92df4c6e1294d9b8a58e0",
        "vcs": {"git": {"sha1": "6b996d994df0f333c943e77fba2cc35ee484cabe"}, "path_in_vcs": ""},
        "reason": "src/bwe is a port from Google's WebRTC; src/packet has code of webrtc-rs, a rewrite of Pion.",
        "texts": {
            "LICENSE-Pion": ("pion-sctp/LICENSE",
                "83e4dd21429a91fb7cea67a476032a9641425e5355df2e0f589a738b6ec9fd2c",
                "https://github.com/pion/sctp", "v1.7.12", "LICENSE"),
            "LICENSE-WebRTC": ("str0m-0.26.0/LICENSE-WebRTC",
                "ab00a482b6a3902e40211b43c5d0441962ea99b6cc7c25c0f243fa270b78d482",
                "https://webrtc.googlesource.com/src", "bd3d2d31501d3acabd9bd54a7bb1f615f6e1345b", "LICENSE"),
            "LICENSE-webrtc-rs": ("str0m-0.26.0/LICENSE-webrtc-rs",
                "56cc6c08157f4faf70d351b3a7ceac143399d5359a78c180e06dcd0390784f4d",
                "https://github.com/webrtc-rs/webrtc", "c30b5c1db4668bb1314f32e0121270e1bb1dac7a", "rtp/LICENSE-MIT"),
            "PATENTS-WebRTC": ("str0m-0.26.0/PATENTS-WebRTC",
                "01462e2068d1a04c2274f3389773014c14ed9bc3446b28303543bd3e3c064145",
                "https://webrtc.googlesource.com/src", "bd3d2d31501d3acabd9bd54a7bb1f615f6e1345b", "PATENTS"),
        }},
    "str0m-proto@0.8.0": {
        "archive": "e6a9a46a0f013add7a1d0d53d9bc92c85c1ac95243140fe0d073fb6e57c99b63",
        "vcs": {"git": {"sha1": "5f2183ce7c67117cd1960dfeb11bed11fc188b66"}, "path_in_vcs": "crates/proto"},
        "reason": "The package has no licence file.",
        "texts": {
            "LICENSE-MIT": ("str0m-repository/LICENSE-MIT",
                "5b460f37be48ac4cf2181596181cc6cae432fc2caae05944873f380730829a4b",
                "https://github.com/algesten/str0m", "5f2183ce7c67117cd1960dfeb11bed11fc188b66", "LICENSE-MIT.txt"),
        }},
}
RING = "ring@0.17.14"
RING_LINKS = "ring_core_0_17_14_"
RING_SHA256 = "a4689e6c2294d81e88dc6261c768b63bc4fcdb852be6d1352498b114f61383b7"
RING_NOTICES = {"LICENSE", "LICENSE-BoringSSL", "LICENSE-other-bits", "src/polyfill/once_cell/LICENSE-APACHE",
                "src/polyfill/once_cell/LICENSE-MIT", "third_party/fiat/LICENSE"}
RING_REPO = "https://github.com/briansmith/ring"
RING_VCS = "2723abbca9e83347d82b056d5b239c6604f786df"
FIAT_PATH = "third_party/fiat/"
FIAT_AUTHORS_BLOB = "b67f8f97c1585893b44d009ee717b341f79d4ead"
FIAT_AUTHORS_SHA256 = "ad74c036a6afaedc418fed65f171c877c2f74a4c70938a03930aa11c98a20508"
# Every regular file in the locked archive's Fiat subtree matched the Git
# blob in the exact ring revision, including files inactive on some targets.
FIAT_SOURCE_SHA256 = {
    "LICENSE": "9eacbcb81be660840c714a560a9d65ba07913db98dd4baf969f78dd499fdd60f",
    "asm/fiat_curve25519_adx_mul.S": "98dc96d4d48c8c8c533cb81456e5e543e1f54cc3523de8dda991da599a9fc6ec",
    "asm/fiat_curve25519_adx_square.S": "1303960a7bc3af812f039a708a852daf36d5b5f1c1d177f4ddff5d7da22323d1",
    "curve25519_32.h": "7a0cf7a38603186c95a90e5b3a0faa6175b9217f1a06ea1e4040dee6153da68f",
    "curve25519_64.h": "667579239122a91d03f3add822c8b81a08df30212fa5ff86b5de9a77f134096f",
    "curve25519_64_adx.h": "a337e02d9838e43ae89bb402382f7349d82aa72ee883527a2ea5abbcb07e7768",
    "curve25519_64_msvc.h": "d65f92642124d6f0e45950845aed6194fb299e0c69a95109744c5a5d29d133dc",
    "p256_32.h": "0078a1d7723f9707a35488e14fad497514b482df3af368ef908bd79dbbf5dd83",
    "p256_64.h": "c5f54bc513da6de13cfec3334ed095786a46ca25352a5e038437095157c4aa03",
    "p256_64_msvc.h": "5a36a2b959c2b68ac7f197f472bee55d58f7ec58dda6c226f565d6bd721dbeda",
}
NATIVE_BLOCKERS = (
    "Verify target-specific native C and assembly input manifests, bundle attribution and generated/static outputs.",
    "Verify inclusion of the per-file attribution in the intended distribution.",
    "Verify final links, linked runtime/toolchain inputs and redistribution obligations on the intended build hosts.",
)
UNICODE_DATA = {"icu_normalizer_data@2.4.0", "icu_properties_data@2.4.0", "unicode-ident@1.0.27"}
# Who holds the rights often stands only in single source files, with or without a year.
COPYRIGHT = re.compile(r"(?i)^(?:portions )?copyright (?!notice|owner|holder|and |or )\S|copyright .*[0-9]{4}|(?:©|\(c\)) ?[0-9]{4}")
MAX_ARCHIVE = 64 * 1024 * 1024
MAX_FILES = 50000
MAX_MEMBER_TOTAL = 256 * 1024 * 1024


def canonical(value):
    return (json.dumps(value, sort_keys=True, indent=2, ensure_ascii=True) + "\n").encode()


def run(root, *args):
    return subprocess.check_output(args, cwd=root, stderr=subprocess.PIPE).decode("utf-8")


def identity(package):
    return package["name"] + "@" + package["version"]


def parse_tree(text, packages, root_key):
    """Cargo's non-deduplicated ASCII tree preserves actual host/build edges.

    Propagate host role through all descendants of a build edge or proc macro.
    Keep separate resolved feature sets per role rather than unifying them.
    Reject unknown output, do not guess a new Cargo format.
    """
    stack = []
    build = set()
    units = {}
    edges = set()
    for line in text.splitlines():
        heading = HEADING.fullmatch(line)
        if heading:
            depth = len(heading["indent"]) // 4 + 1
            require(0 < depth <= len(stack), "invalid build heading")
            stack = stack[:depth]
            build = {d for d in build if d < depth}
            build.add(depth)
            continue
        row = TREE.fullmatch(line)
        require(row is not None and (row["branch"] or not row["indent"]), "unexpected Cargo tree row")
        depth = len(row["indent"]) // 4 + bool(row["branch"])
        require(depth <= len(stack), "invalid Cargo tree depth")
        key = row["name"] + "@" + row["version"]
        require(key in packages, f"tree package not in metadata: {key}")
        if depth == 0:
            require(not stack and key == root_key, "unexpected Cargo tree root")
        stack = stack[:depth]
        build = {d for d in build if d <= depth}
        proc = any("proc-macro" in item["kind"] for item in packages[key]["targets"])
        role = "host-build" if depth in build or proc or (stack and stack[-1][1] == "host-build") else "target"
        features = tuple(sorted(set(row["features"].split(",")) - {""}))
        unit = (key, role, features)
        units[unit] = None
        if stack:
            kind = "build" if depth in build else "normal"
            edges.add((stack[-1], unit, kind))
        stack.append(unit)
    require(bool(units), "empty Cargo tree")
    return sorted(units), sorted(edges)


def listed_packages(text, packages):
    """The packages in a Cargo tree without branches, one on each line."""
    found = set()
    for line in filter(None, text.splitlines()):
        row = re.fullmatch(r"(\S+) v(\S+)(?: \([^\n]*\))*", line)
        require(row is not None and f"{row[1]}@{row[2]}" in packages, "unexpected Cargo tree row")
        found.add(f"{row[1]}@{row[2]}")
    require(bool(found), "empty Cargo tree")
    return found


def active_platform(predicate, triple, cfg):
    """Evaluate Cargo's target predicates against rustc's cfg for this triple."""
    if predicate is None:
        return True
    require(isinstance(predicate, str), "invalid Cargo target predicate")
    if not predicate.startswith("cfg("):
        require(re.fullmatch(r"[A-Za-z0-9_.-]+", predicate) is not None, "invalid target triple predicate")
        return predicate == triple
    tokens = []
    pos = 0
    while pos < len(predicate):
        match = CFG_TOKEN.match(predicate, pos)
        require(match is not None and len(tokens) < 512, "unsupported Cargo cfg syntax")
        tokens.append(match[1])
        pos = match.end()
    it = iter(tokens)
    token = next(it, None)

    def take(expected=None):
        nonlocal token
        value = token
        require(value is not None and (expected is None or value == expected), "invalid Cargo cfg syntax")
        token = next(it, None)
        return value

    def expr(depth=0):
        require(depth < 32, "Cargo cfg nesting exceeds limit")
        name = take()
        require(re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*", name) is not None, "invalid Cargo cfg identifier")
        if token == "=":
            take("=")
            value = take()
            require(value.startswith('"'), "invalid Cargo cfg value")
            return f"{name}={value}" in cfg
        if token != "(":
            return name in cfg
        require(name in ("all", "any", "not"), "unsupported Cargo cfg function")
        take("(")
        values = []
        while token != ")":
            values.append(expr(depth + 1))
            if token != ",":
                break
            take(",")
        take(")")
        if name == "not":
            require(len(values) == 1, "invalid Cargo cfg not()")
            return not values[0]
        return all(values) if name == "all" else any(values)

    take("cfg")
    take("(")
    result = expr()
    take(")")
    require(token is None, "trailing Cargo cfg tokens")
    return result


def corroborate_edges(edges, packages, nodes, target, host, cfgs):
    for parent, child, kind in edges:
        parent_id, child_id = packages[parent[0]]["id"], packages[child[0]]["id"]
        platform = host if kind == "build" or parent[1] == "host-build" else target
        require(any(dep["pkg"] == child_id and any(
            (k["kind"] or "normal") == kind and active_platform(k["target"], platform, cfgs[platform])
            for k in dep["dep_kinds"]) for dep in nodes[parent_id]["deps"]),
            f"no active Cargo metadata edge: {parent[0]} -> {child[0]} ({kind}, {platform})")


def require_exact_selections(policy, reviewed):
    require(isinstance(policy, dict), "invalid crate selections")
    missing, stale = reviewed - set(policy), set(policy) - reviewed
    require(not (missing or stale), f"crate selections differ from supported target union; "
            f"missing: {', '.join(sorted(missing)) or '-'}; stale: {', '.join(sorted(stale)) or '-'}")


def hash_file(path):
    require(path.is_file() and not path.is_symlink(), "missing or unsafe input file")
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def safe_relative(name):
    parts = name.split("/")
    return (bool(name) and not any(p in ("", ".", "..") for p in parts) and "\\" not in name
            and not any(ord(c) < 32 or ord(c) == 127 for c in name))


def archive_contents(archive, stem, checksum, extracted, text_paths):
    """Check locked archive AND the files Cargo actually reads, not just metadata."""
    require(archive.is_file() and not archive.is_symlink() and archive.stat().st_size <= MAX_ARCHIVE,
            f"missing or oversized crate archive: {stem}")
    blob = archive.read_bytes()
    require(sha(blob) == checksum, f"crate checksum mismatch: {stem}")
    require(extracted.is_dir() and not extracted.is_symlink(), f"missing extracted crate: {stem}")
    files, notices = {}, {}
    total = 0
    manifest = None
    with tarfile.open(fileobj=io.BytesIO(blob), mode="r:gz") as tar:
        seen = set()
        for member in tar:
            require(len(seen) < MAX_FILES and member.name not in seen, f"invalid archive members: {stem}")
            seen.add(member.name)
            if member.isdir() and member.name == stem:
                continue
            prefix = stem + "/"
            require(member.name.startswith(prefix), f"unexpected archive root: {stem}")
            name = member.name[len(prefix):]
            require(safe_relative(name) and (member.isdir() or member.isfile()), f"unsafe archive member: {stem}")
            if member.isdir():
                continue
            total += member.size
            require(total <= MAX_MEMBER_TOTAL, f"archive expansion limit: {stem}")
            require(name != ".cargo-ok", f"reserved archive member: {stem}")
            path = extracted / name
            require(all(not (extracted / parent).is_symlink() for parent in PurePosixPath(name).parents),
                    f"unsafe extracted path: {stem}")
            data = tar.extractfile(member).read()
            digest = sha(data)
            require(hash_file(path) == digest, f"extracted source mismatch: {stem}/{name}")
            files[name] = digest
            if name == "Cargo.toml":
                manifest = tomllib.loads(data.decode("utf-8"))["package"]
            if name in text_paths or any(token in PurePosixPath(name).name.lower() for token in NOTICE_MARKERS):
                notices[name] = data
    actual = set()
    for path in extracted.rglob("*"):
        require(not path.is_symlink() and (path.is_file() or path.is_dir()), f"unsafe extracted member: {stem}")
        if path.is_file():
            actual.add(path.relative_to(extracted).as_posix())
    require(actual - {".cargo-ok"} == files.keys(), f"extracted source membership mismatch: {stem}")
    require(manifest is not None, f"crate archive missing manifest: {stem}")
    return manifest, notices, files


def asn_upstream_notices(checksum, manifest, notices, files, vcs, read_upstream):
    """Recover only the exact repository-root texts of this specific archive.

    The original manifest, source and test were matched byte-for-byte to the
    pinned Git tree. Runtime verification needs no network or inferred text.
    """
    require(checksum == ASN_IMPL_SHA256 and manifest.get("repository") == ASN_IMPL_REPO and
            manifest.get("license") == "MIT/Apache-2.0" and not notices and
            vcs == {"git": {"sha1": ASN_IMPL_VCS}, "path_in_vcs": "impl"} and
            set(files) == {*ASN_IMPL_SOURCE, "Cargo.toml", ".cargo_vcs_info.json"} and
            all(files[name] == digest for name, digest in ASN_IMPL_SOURCE.items()),
            "ASN upstream evidence applies only to the exact verified archive and source revision")
    result = {}
    for name, digest in ASN_IMPL_TEXTS.items():
        data = read_upstream(f"release/rights/upstream/asn1-rs-impl-0.2.0/{name}")
        require(sha(data) == digest, f"ASN upstream license checksum mismatch: {name}")
        result[f"upstream/{name}"] = data
    return result


CFG_ALIASES = "cfg_aliases@0.2.2"
CFG_ARCHIVE = "f079e83a288787bcd14a6aea84cee5c87a67c5a3e660c30f557a3d24761b3527"
CFG_VCS = "e069ce61e00fee423ac1dbe6a897f228f1774716"
CFG_PACKAGED = {"LICENSE": "31b94860253d8ec7b4529f51901044d3b459d6292d996504a36b1bae3a36a812",
                "NOTICES.md": "1e2b7ade3fb228130408b9990cae6a7618eb314c75aa0b164bfe485d9d9756ee"}
TECTONIC_TEXTS = {"LICENSE": "814a258f76e420b25cb3c07172eb2b3956f34cefbf0a650413b78e65c425f306",
                  "COPYRIGHT": "9b91ad9c3919a71788ecd6f56a7376b46f34790c2f6d5b7be9f08c73e8854582"}


def tectonic_notices(checksum, row, vcs, read_upstream):
    # The macro adapts Tectonic code; this is not a byte-identical source claim.
    require(checksum == CFG_ARCHIVE and row["selected_texts"] == {"MIT": "LICENSE"} and
            vcs == {"git": {"sha1": CFG_VCS}, "path_in_vcs": ""}, "unreviewed cfg_aliases provenance")
    result = {}
    for name, digest in TECTONIC_TEXTS.items():
        data = read_upstream(f"release/rights/upstream/tectonic-cfg-support/{name}")
        require(sha(data) == digest, f"Tectonic attribution checksum mismatch: {name}")
        result[f"upstream/tectonic-cfg-support/{name}"] = data
    return result


def added_texts(key, checksum, notices, vcs, read_upstream):
    """The texts of ADDED_TEXTS for this package, and where they come from."""
    entry = ADDED_TEXTS[key]
    require(checksum == entry["archive"] and vcs == entry["vcs"], f"unreviewed archive or source revision: {key}")
    result, sources = {}, {}
    for name, (local, digest, repository, revision, path) in entry["texts"].items():
        data = read_upstream(f"release/rights/upstream/{local}")
        require(sha(data) == digest, f"upstream text checksum mismatch: {key}: {name}")
        require(f"upstream/{name}" not in notices, f"the package has this text itself: {key}: {name}")
        result[f"upstream/{name}"] = data
        sources[name] = {"repository": repository, "revision": revision, "path": path, "sha256": digest}
    return result, {"reason": entry["reason"], "texts": sources}


def selected_notices(key, package, checksum, manifest, notices, files, policy):
    require(key in policy, f"unreviewed crate: {key}")
    row = policy[key]
    fields = {"sha256", "declared", "selected_texts", "notices"}
    require(isinstance(row, dict) and set(row) - {"exception"} == fields, f"invalid rights selection: {key}")
    declared = manifest.get("license")
    require(row["sha256"] == checksum and row["declared"] == declared == package["license"],
            f"rights declaration or archive pin mismatch: {key}")
    links = manifest.get("links")
    require(links == package.get("links"), f"native link declaration mismatch: {key}")
    if links is not None or key == RING:
        require(key == RING and checksum == RING_SHA256 and links == RING_LINKS and
                declared == "Apache-2.0 AND ISC" and RING_NOTICES <= notices.keys() and
                row["selected_texts"] == {"Apache-2.0": "LICENSE-BoringSSL", "ISC": "LICENSE-other-bits"},
                f"unsupported native link dependency: {key}")
    license_file = manifest.get("license-file")
    if license_file:
        require(safe_relative(license_file) and license_file in files and license_file in notices,
                f"unreviewed license-file: {key}")
    require(package.get("license_file") == license_file, f"license-file mismatch: {key}")
    # Recognise only simple alternatives and the explicitly supported complete
    # compound expressions. No substring matches or ad hoc SPDX waivers.
    require(isinstance(declared, str), f"missing SPDX declaration: {key}")
    alternatives = declared.split(" OR ")
    if declared == "MIT/Apache-2.0":
        require(isinstance(row.get("exception"), str) and row["exception"].strip(), f"legacy license needs exception: {key}")
        alternatives = ["MIT", "Apache-2.0"]
    else:
        require("exception" not in row, f"unsupported exception: {key}")
    valid = COMPOUND_SELECTIONS.get(declared)
    if key in PNG_MIT_PINS:
        pin, expression, text = PNG_MIT_PINS[key]
        require((checksum, declared, row["selected_texts"]) == (pin, expression, {"MIT": text}),
                f"unsupported PNG dependency license pin: {key}")
        valid = {("MIT",)}
    elif key in JPEG_MIT_PINS:
        pin, expression, text = JPEG_MIT_PINS[key]
        require((checksum, declared, row["selected_texts"]) == (pin, expression, {"MIT": text}),
                f"unsupported JPEG dependency license pin: {key}")
        valid = {("MIT",)}
    elif key in WEBRTC_MIT_PINS:
        pin, expression, text = WEBRTC_MIT_PINS[key]
        require((checksum, declared, row["selected_texts"]) == (pin, expression, {"MIT": text}),
                f"unsupported WebRTC dependency license pin: {key}")
        valid = {("MIT",)}
    elif key == WIDE_ZLIB[0]:
        require((key, checksum, declared, row["selected_texts"]) == (*WIDE_ZLIB[:3], {"Zlib": WIDE_ZLIB[3]}),
                "wide requires the exact Zlib selection, the only text that it has")
        valid = {("Zlib",)}
    elif declared == "Unlicense OR MIT" and UNLICENSE_MIT.get(key) == checksum:
        require(row["selected_texts"] == {"MIT": "LICENSE-MIT"} and
                {"COPYING", "LICENSE-MIT", "UNLICENSE"} <= notices.keys(),
                f"the exact MIT selection and the packaged alternatives are required: {key}")
        valid = {("MIT",)}
    if valid is None:
        require(all(a in SELECTABLE for a in alternatives), f"unsupported license expression: {key}")
        valid = {(alternative,) for alternative in alternatives}
    texts = row["selected_texts"]
    require(isinstance(texts, dict) and tuple(sorted(texts)) in valid,
            f"unsupported or unselected license expression: {key}")
    if key == "unicode-ident@1.0.27":
        require(texts.get("Unicode-3.0") == "LICENSE-UNICODE" and
                (texts.get("MIT") == "LICENSE-MIT" or texts.get("Apache-2.0") == "LICENSE-APACHE"),
                "unicode-ident requires separate Rust and Unicode license texts")
    if key == ASN_IMPL:
        require(checksum == ASN_IMPL_SHA256 and texts == {"MIT": "upstream/LICENSE-MIT"} and
                all(sha(notices.get(f"upstream/{name}", b"")) == digest for name, digest in ASN_IMPL_TEXTS.items()),
                "ASN requires the exact verified upstream MIT selection and alternative")
    require(row["notices"] == sorted(notices) and bool(notices), f"missing or changed notice paths: {key}")
    require(all(isinstance(path, str) and path in notices and notices[path].strip() for path in texts.values()) and
            len(set(texts.values())) == len(texts),
            f"missing selected license text: {key}")
    return row


def ring_fiat_provenance(checksum, files, vcs):
    require(checksum == RING_SHA256 and vcs == {"git": {"sha1": RING_VCS, "dirty": True}, "path_in_vcs": ""}
            and vcs["git"]["dirty"] is True, "unsupported ring archive or VCS pin for Fiat evidence")
    subtree = {path.removeprefix(FIAT_PATH): digest for path, digest in files.items() if path.startswith(FIAT_PATH)}
    require(subtree == FIAT_SOURCE_SHA256, "ring Fiat source subtree membership or digest mismatch")
    return {"status": "source-reference-and-authors", "repository": RING_REPO, "revision": RING_VCS,
            "archive_vcs_dirty": True, "path": FIAT_PATH.removesuffix("/"),
            "matched_source_sha256": subtree,
            "authors": {"path": FIAT_PATH + "AUTHORS", "git_blob": FIAT_AUTHORS_BLOB,
                        "sha256": FIAT_AUTHORS_SHA256, "bundled": True}}


def copyright_lines(contents):
    """The lines about copyright in source files, once each. Skips files that are not text."""
    found = set()
    for data in contents:
        try:
            text = data.decode() if b"\0" not in data else ""
        except UnicodeDecodeError:
            continue
        lines = (line.strip(" \t/*#;@!-") for line in text.splitlines())
        found.update(line for line in lines if len(line) <= 300 and COPYRIGHT.search(line))
    return "".join(f"{line}\n" for line in sorted(found)).encode()


def verify_crate(package, locked, policy, cache, read_upstream):
    key = identity(package)
    require(package["source"] == SOURCE and locked.get("source") == SOURCE, f"unsupported crate source: {key}")
    checksum = locked.get("checksum", "")
    require(HEX.fullmatch(checksum) is not None, f"missing crate checksum: {key}")
    stem = package["name"] + "-" + package["version"]
    extracted = Path(package["manifest_path"]).parent
    require(extracted.name == stem and extracted.parent.parent == cache / "src", f"unexpected crate source path: {key}")
    archive = cache / "cache" / extracted.parent.name / (stem + ".crate")
    require(key in policy, f"unreviewed crate: {key}")
    manifest, notices, files = archive_contents(archive, stem, checksum, extracted, policy[key]["notices"])
    require(identity(manifest) == key, f"archive identity mismatch: {key}")
    if key == ASN_IMPL:
        vcs = (extracted / ".cargo_vcs_info.json").read_bytes()
        require(files.get(".cargo_vcs_info.json") == sha(vcs), "ASN VCS evidence changed during verification")
        notices = asn_upstream_notices(checksum, manifest, notices, files, decode(vcs, "ASN crate VCS"), read_upstream)
    if key in ADDED_TEXTS:
        vcs = (extracted / ".cargo_vcs_info.json").read_bytes()
        require(files.get(".cargo_vcs_info.json") == sha(vcs), f"VCS evidence changed during verification: {key}")
        extra, added = added_texts(key, checksum, notices, decode(vcs, "crate VCS"), read_upstream)
        notices = {**notices, **extra}
    row = selected_notices(key, package, checksum, manifest, notices, files, policy)
    component = {"id": key, "source": SOURCE, "archive_sha256": checksum, "license_declared": row["declared"],
                 "license_selected": " AND ".join(sorted(row["selected_texts"])), "selected_texts": row["selected_texts"],
                 "selection_exception": row.get("exception"),
                 "has_build_script": any("custom-build" in t["kind"] for t in package["targets"]),
                 "notice_sha256": {name: sha(data) for name, data in notices.items()}}
    if key == ASN_IMPL:
        component["upstream_notices"] = {"repository": ASN_IMPL_REPO, "revision": ASN_IMPL_VCS,
                                         "crate_path": "impl", "matched_source_sha256": ASN_IMPL_SOURCE,
                                         "license_sha256": ASN_IMPL_TEXTS}
    if key in ADDED_TEXTS:
        component["upstream_notices"] = added
    if package["name"] == "cfg_aliases":
        vcs = (extracted / ".cargo_vcs_info.json").read_bytes()
        require(key == CFG_ALIASES and files.get(".cargo_vcs_info.json") == sha(vcs) and
                component["notice_sha256"] == CFG_PACKAGED, "unexpected cfg_aliases archive evidence")
        extra = tectonic_notices(checksum, row, decode(vcs, "cfg_aliases VCS"), read_upstream)
        component["upstream_notices"] = {
            "repository": "https://github.com/tectonic-typesetting/tectonic",
            "revision": "f2439b936470ad27bdf92882064bc4702ee01899",
            "copyright_excerpt": "cfg_support/src/lib.rs:1-2",
            "source_sha256": "682c8c9480ec08b617d411f9eb2154d93deeed1a034484363b63f7d3713fc0ff",
            "supplemental_sha256": {name: sha(data) for name, data in extra.items()}}
        notices.update(extra)
    if key == RING:
        vcs = (extracted / ".cargo_vcs_info.json").read_bytes()
        require(files.get(".cargo_vcs_info.json") == sha(vcs), "ring VCS evidence changed during verification")
        component["fiat_provenance"] = ring_fiat_provenance(checksum, files, decode(vcs, "ring crate VCS"))
        authors = read_upstream("release/rights/upstream/ring-0.17.14/AUTHORS")
        require(sha(authors) == FIAT_AUTHORS_SHA256, "Fiat AUTHORS checksum mismatch")
        notices[f"upstream/{FIAT_PATH}AUTHORS"] = authors
        component["native"] = {"links": RING_LINKS, "status": "unverified", "blockers": NATIVE_BLOCKERS,
                               "candidate_source_sha256": {name: files[name] for name in files
                                if name == "build.rs" or name.startswith(("crypto/", "include/", "pregenerated/",
                                                                           "third_party/", "src/polyfill/once_cell/"))}}
    if key in UNICODE_DATA:
        data_paths = {name for name in files if name.startswith("data/")} if key != "unicode-ident@1.0.27" else {"src/tables.rs"}
        require(data_paths and data_paths <= files.keys(), f"missing generated Unicode data: {key}")
        component["generated_data_sha256"] = {name: files[name] for name in data_paths}
    if key == "zune-jpeg@0.5.17":
        require(JPEG_BORROWED <= files.keys(), "missing JPEG attribution sources")
        component["redistribution"] = {"status": "blocked", "blocker": JPEG_BLOCKER,
                                       "attribution_source_sha256": {name: files[name] for name in sorted(JPEG_BORROWED)}}
    if lines := copyright_lines((extracted / name).read_bytes() for name in sorted(files.keys() - notices.keys())):
        notices["copyright lines in the source files"] = lines
    return component, notices


def require_clean(root, commit):
    require(run(root, "git", "--no-replace-objects", "rev-parse", "HEAD").strip() == commit and
            not run(root, "git", "status", "--porcelain", "--untracked-files=all") and
            not run(root, "git", "ls-files", "--others", "--ignored", "--exclude-standard", "--", "engine"),
            "candidate checkout must be clean and match commit")


def require_canonical_config(root, cargo_home):
    dirs = [*(p / ".cargo" for p in (root, *root.parents)), cargo_home]
    for directory in dirs:
        require(not any(os.path.lexists(directory / name) for name in ("config", "config.toml")),
                "Cargo configuration overrides are unsupported")
    # Linker overrides don't participate in Cargo's source resolution; this
    # generator cannot attest linker flags, behavior or linked bytes.
    for name in os.environ:
        if name.startswith(("CARGO_", "RUSTC", "RUSTFLAGS")):
            require(name == "CARGO_HOME" or re.fullmatch(r"CARGO_TARGET_[A-Z0-9_]+_LINKER", name),
                    f"Cargo/Rust compiler environment override is unsupported: {name}")


def production_targets(root, package):
    """Accept only the exact library and foreground binary of the approved package."""
    seen = set()
    for item in package["targets"]:
        kind = tuple(item["kind"])
        if kind in (("test",), ("bench",), ("example",)):  # `cargo build` leaves these out
            continue
        require(len(kind) == 1 and kind[0] in PRODUCTION_TARGETS and kind[0] not in seen,
                "unsupported engine artifact kind or duplicate production target")
        name, source = PRODUCTION_TARGETS[kind[0]]
        require(item["name"] == name and item["src_path"] == str(root / source) and
                item["crate_types"] == list(kind) and not item.get("required-features", []),
                "unsupported engine production target identity")
        seen.add(kind[0])
    require(seen == PRODUCTION_TARGETS.keys(), "missing required engine production target")
    return [{"kind": kind, "name": name, "path": source}
            for kind, (name, source) in PRODUCTION_TARGETS.items()]


def own_packages(root, packages, members):
    """The engine, and the workspace's other packages with their folders. Refuses any that OWN does not name."""
    names = {key: package["name"] for key, package in packages.items() if package["id"] in members}
    require(len(names) == len(members) == len(set(names.values())) and ROOT in names.values() and
            set(names.values()) <= {ROOT, *OWN}, "unexpected workspace membership")
    folders = {}
    for key, name in names.items():
        package, folder = packages[key], OWN.get(name, "engine")
        require(package["source"] is None and package["license"] == "Apache-2.0" and
                Path(package["manifest_path"]) == root / folder / "Cargo.toml", f"unexpected licence or source: {key}")
        if name == ROOT:
            root_key = key
            continue
        # No build script and nothing else that runs while building; tests do not ship.
        targets = [item for item in package["targets"] if item["kind"] != ["test"]]
        require([(item["kind"], item["crate_types"], item["src_path"]) for item in targets] ==
                [(["lib"], ["lib"], str(root / folder / "src/lib.rs"))], f"unexpected targets: {key}")
        folders[key] = folder
    return root_key, folders


def generate(root, commit, target, cargo_home):
    """The source evidence: its SBOM, and the notices of every package."""
    sbom, own_license, texts = collect(root, commit, target, cargo_home)
    parts = [b"Cassist Rust library and foreground binary source notices; standalone release rights remain blocked.\n"
             b"These are packaged source notices, not an inventory of final linked bytes.\n\n"
             b"cassist-engine: Apache-2.0\n\n", own_license, b"\n"]
    for component in sbom["components"]:
        key = component["id"]
        if "redistribution" in component:
            parts.extend([f"\n--- {key}: REDISTRIBUTION BLOCKED ---\n".encode(),
                          component["redistribution"]["blocker"].encode(), b"\n"])
        parts.append(notice_text(component, texts[key]))
    return {"rust-sbom.json": canonical(sbom), "third-party-notices.txt": b"".join(parts)}


def notice_text(component, notices):
    return b"".join(f"\n--- {component['id']}/{name} (selected: {component['license_selected']}) ---\n".encode() + data + b"\n"
                    for name, data in sorted(notices.items()))


def collect(root, commit, target, cargo_home):
    require(target in TARGETS, "unsupported engine target")
    require(re.fullmatch(r"[a-f0-9]{40}|[a-f0-9]{64}", commit) is not None, "full commit required")
    require_clean(root, commit)
    require_canonical_config(root, cargo_home)
    cargo = run(root, "cargo", "-Vv")
    rustc = run(root, "rustc", "-vV")
    host_lines = [line.removeprefix("host: ") for line in cargo.splitlines() if line.startswith("host: ")]
    require(len(host_lines) == 1 and "host: " + host_lines[0] in rustc.splitlines(), "Cargo/rustc host mismatch")
    host = host_lines[0]
    # Metadata is a superset when both platforms are requested. Cargo tree's
    # resolver-2 host/target and feature traversal provides the actual closure.
    flags = ["--locked", "--offline"]
    platforms = sorted(set(TARGETS) | {host})
    cfgs = {platform: set(run(root, "rustc", "--print", "cfg", "--target", platform).splitlines())
            for platform in platforms}
    metadata = decode(run(root, "cargo", "metadata", "--format-version", "1", *flags,
                          *(arg for platform in platforms for arg in ("--filter-platform", platform))).encode(),
                      "Cargo metadata")
    require(metadata["version"] == 1, "unexpected Cargo metadata version")
    packages = {identity(p): p for p in metadata["packages"]}
    require(len(packages) == len(metadata["packages"]), "ambiguous package identity")
    root_key, own = own_packages(root, packages, metadata["workspace_members"])
    artifacts = production_targets(root, packages[root_key])
    nodes = {node["id"]: node for node in metadata["resolve"]["nodes"]}
    reviewed, every = set(), set()
    for platform in sorted(TARGETS):
        tree = run(root, "cargo", "tree", *flags, "-p", ROOT, "--target", platform, "-e", "normal,build",
                   "--charset", "ascii", "--color", "never", "--no-dedupe", "--format", "{p}|{f}")
        platform_units, platform_edges = parse_tree(tree, packages, root_key)
        corroborate_edges(platform_edges, packages, nodes, platform, host, cfgs)
        reviewed.update(u[0] for u in platform_units if u[0] != root_key and u[0] not in own)
        if platform == target:
            units, edges = platform_units, platform_edges
        every |= listed_packages(run(root, "cargo", "tree", *flags, "--workspace", "--target", platform, "-e", "normal,build,dev",
                                     "--color", "never", "--prefix", "none", "--format", "{p}"), packages)
    # Only tests, benches, examples or a package of our own that is not used yet need these. They are
    # checked like the others, but are in neither the SBOM nor the notices, because they do not ship.
    unshipped = every - reviewed - own.keys() - {root_key}
    reviewed |= unshipped
    lock_bytes = committed_input(root, commit, "Cargo.lock")
    lock = tomllib.loads(lock_bytes.decode())
    require(lock["version"] == 4, "unsupported Cargo lock format")
    locked = {identity(p): p for p in lock["package"]}
    require(len(locked) == len(lock["package"]), "ambiguous lock package identity")
    policy_bytes = committed_input(root, commit, "release/rights/selections.json")
    policy = decode(policy_bytes, "rights policy")
    require(set(policy) == {"schema", "crates"} and policy["schema"] == 2, "unsupported rights policy")
    require_exact_selections(policy["crates"], reviewed)
    for key in reviewed:
        require(key in locked and locked[key].get("source") == packages[key]["source"] == SOURCE and
                HEX.fullmatch(locked[key].get("checksum", "")) is not None and
                policy["crates"][key]["sha256"] == locked[key]["checksum"], f"unlocked or changed union crate: {key}")
    components, texts = [], {}
    own_license = committed_input(root, commit, "LICENSES/Apache-2.0.txt")
    for name in ("Cargo.toml", "engine/Cargo.toml", *(f"{folder}/{name}" for folder in own.values()
                                                     for name in ("Cargo.toml", "src/lib.rs"))):
        committed_input(root, commit, name)
    for artifact in artifacts:
        committed_input(root, commit, artifact["path"])
    for key in sorted({u[0] for u in units}):
        require(key in locked, f"package not in lock: {key}")
        if key == root_key or key in own:
            require(not {"source", "checksum"} & set(locked[key]), f"not our own package: {key}")
            continue
        component, notices = verify_crate(packages[key], locked[key], policy["crates"], cargo_home / "registry",
                                         lambda name: committed_input(root, commit, name))
        components.append(component)
        texts[key] = notices
    for key in sorted(unshipped):
        verify_crate(packages[key], locked[key], policy["crates"], cargo_home / "registry",
                     lambda name: committed_input(root, commit, name))
    def unit(u):
        return {"package": u[0], "role": u[1], "features": list(u[2])}
    sbom = {"schema": 3, "scope": "rust-library-and-foreground-source-closure", "commit": commit,
                     "target": target, "release_target": TARGETS[target], "host": host,
                     "cargo_version": cargo.splitlines()[0], "rustc_version": rustc.splitlines()[0],
                     "root_license_sha256": sha(own_license),
                     "cargo_lock_sha256": sha(lock_bytes), "rights_policy_sha256": sha(policy_bytes),
                     "build": ["cargo", "build", *flags, "--workspace", "--release", "--target", target],
                     "artifact_kind": "library-and-foreground-binary", "production_targets": artifacts,
                     "release_rights": "blocked", "root": root_key, "root_license": "Apache-2.0",
                     "own_packages": [{"id": key, "path": folder, "license": "Apache-2.0"} for key, folder in sorted(own.items())
                                      if any(u[0] == key for u in units)],
                     "components": components, "units": [unit(u) for u in units],
                     "edges": [{"from": unit(a), "to": unit(b), "kind": k} for a, b, k in edges],
                     "limits": ["No linked executable, native/system libraries, toolchain runtime, container or other packaging clearance.",
                                "Cargo source graph, not proof of linked bytes or generated code; build scripts not executed."]}
    require_clean(root, commit)
    return sbom, own_license, texts


def committed_input(root, commit, name):
    data = read_regular(root / name, 1024 * 1024)
    require(data == subprocess.check_output(["git", "--no-replace-objects", "show", f"{commit}:{name}"],
                                            cwd=root, stderr=subprocess.PIPE), f"uncommitted input: {name}")
    return data


def write_outputs(destination, outputs):
    if destination.exists():
        require(destination.is_dir() and not destination.is_symlink() and
                {p.name for p in destination.iterdir()} == set(outputs) and
                all(not (destination / name).is_symlink() and (destination / name).is_file() and
                    (destination / name).read_bytes() == data for name, data in outputs.items()),
                "existing output differs; refusing replacement")
        return
    with tempfile.TemporaryDirectory(dir=destination.parent) as temp:
        staging = Path(temp) / "evidence"
        staging.mkdir()
        for name, data in outputs.items():
            (staging / name).write_bytes(data)
        staging.rename(destination)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--commit", required=True)
    parser.add_argument("--target", required=True, choices=TARGETS)
    parser.add_argument("--output", required=True, type=Path)
    args = parser.parse_args(argv)
    root = Path(__file__).resolve().parents[2]
    cargo_home = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo")).resolve()
    try:
        outputs = generate(root, args.commit, args.target, cargo_home)
        outputs["SHA256SUMS"] = "".join(f"{sha(data)}  {name}\n" for name, data in sorted(outputs.items())).encode()
        write_outputs(args.output, outputs)
    except (Invalid, OSError, ValueError, KeyError, TypeError, tarfile.TarError, subprocess.CalledProcessError) as error:
        print(f"Rust rights evidence refused: {error}", file=sys.stderr)
        return 1
    print("Rust library and foreground source evidence generated; standalone release rights remain blocked")
    return 0


if __name__ == "__main__":
    sys.exit(main())
