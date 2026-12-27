# SPDX-License-Identifier: Apache-2.0
"""The release record, the texts made from it, and the checks of the release files. Makes no calls."""

import hashlib
import io
import json
import re
import tarfile
import zipfile

from release.inventory.preflight import COMMIT, HEX, IDENTIFIER, Invalid, decode, match, object_keys, require, schema
from release.versions import Version, platform_versions

REPOSITORY = "troykelly/cassist"
PREPARE = ".github/workflows/release.yml"
PUBLISH = ".github/workflows/release-publish.yml"
SUMS = "SHA256SUMS"
INTEGRATION = "cassist-home-assistant.zip"
ENGINES = {"engine-linux-amd64": ("amd64", "x86_64-unknown-linux-gnu"),
           "engine-linux-arm64": ("arm64", "aarch64-unknown-linux-gnu")}
# Job name in release.yml: what it tests. The runs of each, with minimums, are in hosted-tests.json.
HOSTED = {"integration_with_player": "Home Assistant integration against the real player",
          "installed_player": "End to end with the installed player",
          "going_back": "Update from the release before, and going back by itself"}
# True until both jobs take the archives of the release. Then remove this.
OWN_ENGINE = ("Both tests with the real player build their own player from the same commit. "
              "So they do not test the player files listed above.")
# What each required check of the source commit covers, in the owner's words.
CHECKS = {"check": "player, libraries, licences of the source code and tools, on Linux",
          "macos": "player on a Mac", "receiver": "screens of the Cast receiver, in Chrome"}
EXPECTED_TESTS = "release/flow/hosted-tests.json"
# Every store of the engine, by the word that `--on-trial` uses, and the source with the number of its format.
STORES = {"pairings": "engine/src/lan/persist.rs", "web": "engine/src/acme/store.rs",
          "router": "engine/src/router/state/kept.rs", "book-places": "engine/src/router/state/places.rs",
          "sendspin": "engine/src/sendspin/store.rs"}
PREVIOUS = ("version", "commit", "player_protocol", "pairing_format", "formats")
NOTES = ("summary", "audience", "tested", "not_tested", "limits", "licences")
RECORD = ("version", "channel", "commit", "previous", "targets", "not_included", "player_protocol",
          "pairing_format", "formats", "engines", "never_below", "hosted_tests", "main_ahead", "run", "checks",
          "notes", "files")
MAX_FILE = 256 * 1024**2
MAX_JSON = 1024**2
MAX_TEXT = 60_000  # GitHub is said to accept 65,536 characters in a pull request.


def sha256(data):
    return hashlib.sha256(data).hexdigest()


def path_of(version):
    return f"release/releases/{version}.json"


def file_names(version, targets):
    """Every target needs its files here. An unknown one is refused, not skipped."""
    names = {}
    for target in targets:
        if target in ENGINES:
            names[target] = f"cassist-engine-{version}-linux-{ENGINES[target][0]}.tar"
        else:
            require(target in ("home-assistant-integration", "release-assets"), f"{target}: no release file is known")
            names[target] = INTEGRATION if target == "home-assistant-integration" else SUMS
    return names


def sums(files):
    return "".join(f"{sha256(data)}  {name}\n" for name, data in sorted(files.items())).encode()


# The files themselves. They are only read, never started.

def unpack(name, data):
    folder, found = name.removesuffix(".tar"), {}
    try:
        with tarfile.open(fileobj=io.BytesIO(data), mode="r:") as archive:
            for member in archive:
                if member.name == folder and member.isdir():
                    continue
                inner = member.name.removeprefix(folder + "/")
                require(member.isreg() and inner != member.name and "/" not in inner and inner not in found,
                        f"{name}: unexpected entry")
                found[inner] = archive.extractfile(member).read()
    except (tarfile.TarError, EOFError) as error:
        raise Invalid(f"{name}: not a readable archive") from error
    require({"release.json", "cassist-engine"} <= found.keys(), f"{name}: a file is missing")
    return found


def engine_sums(files, version, targets):
    """The checksum of each engine itself. A kept engine is known by it, not by that of its archive."""
    names = file_names(version, targets)
    return {target: sha256(unpack(names[target], files[names[target]])["cassist-engine"])
            for target in sorted(names.keys() & ENGINES.keys())}


def engine_blockers(name, data, version, commit, target):
    """Check an engine archive, and return what in it forbids publication."""
    found = unpack(name, data)
    about = decode(found["release.json"], f"{name} release.json")
    schema(about, ("version", "commit", "target", "sha256", "network_control", "installer_sha256"),
           f"{name} release.json")
    require((about["version"], about["commit"], about["target"], about["sha256"])
            == (str(version), commit, target, sha256(found["cassist-engine"])), f"{name}: release.json is for another build")
    installer = sha256(found["install"]) if "install" in found else None
    require(about["installer_sha256"] == installer, f"{name}: installer_sha256 does not match the installer")
    blockers = []
    if about["network_control"] is not True:
        blockers.append(f"{name}: the player does not offer network control")
    if installer is None:
        blockers.append(f"{name}: there is no installer")
    return blockers


def check_integration(data, version):
    try:
        with zipfile.ZipFile(io.BytesIO(data)) as archive:
            require(archive.getinfo("manifest.json").file_size <= MAX_JSON, f"{INTEGRATION}: manifest too large")
            manifest = decode(archive.read("manifest.json"), f"{INTEGRATION} manifest")
    except (zipfile.BadZipFile, KeyError) as error:
        raise Invalid(f"{INTEGRATION}: not a readable package") from error
    require(isinstance(manifest, dict) and manifest.get("domain") == "cassist"
            and manifest.get("version") == platform_versions(version).semver, f"{INTEGRATION}: another version")


def check_files(files, version, commit, targets):
    """Check the complete set of files, and return what in them forbids publication."""
    names = file_names(version, targets)
    require(files.keys() == set(names.values()), "not exactly the expected release files")
    require(all(0 < len(data) <= MAX_FILE for data in files.values()), "a release file is empty or too large")
    require(files[SUMS] == sums({name: data for name, data in files.items() if name != SUMS}),
            f"{SUMS} does not match the files")
    check_integration(files[INTEGRATION], version)
    return [blocker for target in sorted(names.keys() & ENGINES.keys())
            for blocker in engine_blockers(names[target], files[names[target]], version, commit, ENGINES[target][1])]


def check_built(files, version, outputs):
    """The files must be those that the build job itself measured, before anything else could run."""
    require(isinstance(outputs, dict), "the build reported no checksums")
    names = {INTEGRATION: "sha256_home_assistant",
             **{f"cassist-engine-{version}-linux-{arch}.tar": f"sha256_linux_{arch}" for arch, _ in ENGINES.values()}}
    for name, output in names.items():
        require(match(HEX, outputs.get(output)), f"{name}: the build reported no usable checksum")
        require(name in files and sha256(files[name]) == outputs[output], f"{name}: changed after the build")


# What the player and the integration say to each other

def player_protocol(engine, client):
    """Read the protocol from the source of both sides. Every place must agree."""
    def one(pattern, text, side):
        found = re.findall(pattern, text)
        require(len(found) == 1, f"cannot read the player protocol of the {side}")
        return found[0]

    name = one(r'(?m)^const SUBPROTOCOL: &str = "([^"]+)";', engine, "engine")
    header, answer = one(r'"(Cassist-Local-Player): ([^\\"]+)\\r\\n"', engine, "engine")
    accepted = one(r'local_player == Some\(b"([^"]+)"\)', engine, "engine")
    client_name = one(r'(?m)^_PROTOCOL = "([^"]+)"', client, "integration")
    client_header = one(r'(?m)^_PLAYER_HEADER = b"([^"]+)"', client, "integration")
    offered = one(r'\(_PLAYER_HEADER, b"([^"]+)"\)', client, "integration")
    expected = one(r'echo == \[b"([^"]+)"\]', client, "integration")
    require(name == client_name and header.lower() == client_header and len({answer, accepted, offered, expected}) == 1,
            "the player and the integration use different protocols")
    return {"subprotocol": name, "local_player": answer}


def pairing_format(storage):
    """The number of the integration's file with the pairings. Another number means another format."""
    found = re.findall(r"(?m)^_VERSION\b.*$", storage)
    number = re.fullmatch(r"_VERSION = ([1-9][0-9]{0,5})", found[0]) if len(found) == 1 else None
    require(number is not None, "cannot read the pairing format of the integration")
    return int(number[1])


def store_format(name, source):
    """The number of the format in which the engine writes this store."""
    found = re.findall(r"(?m)^(?:pub(?:\([a-z:]+\))? )?const VERSION: u(?:8|16|32|64) = ([1-9][0-9]{0,5});", source)
    require(len(found) == 1, f"cannot read the format of the store {name}")
    return int(found[0])


def _formats(value, label):
    require(isinstance(value, dict) and bool(value)
            and all(re.fullmatch(r"[a-z]+(-[a-z]+)*", name) for name in value), f"{label}: invalid names of stores")
    for name, number in value.items():
        _number(number, 1, f"{label}: {name}")


def public_engines(entries):
    """The list of every engine that was released, for the package. One line: checksum, processor, version, formats.

    Give it every record in release/releases/ of the release's own commit, also that of a deleted release.
    The formats are the words of `--on-trial`: every store of the new engine, with 0 if that engine does not have it.
    """
    entries, lines = list(entries), []
    sums = [value for entry in entries for value in entry["engines"].values()]
    # At home the whole list would be refused, and nobody could go back.
    require(len(sums) == len(set(sums)), "two releases have the same engine. Prepare the new one from another commit")
    for entry in sorted(entries, key=lambda entry: Version.parse(entry["version"])):
        gone = entry["formats"].keys() - STORES.keys()
        require(not gone, f"{entry['version']} has a store that this release does not know: {', '.join(sorted(gone))}")
        formats = ",".join(f"{name}={entry['formats'].get(name, 0)}" for name in STORES)
        require(len(formats) <= 200, "the formats of the stores are longer than the 200 signs that the package reads")
        lines += [f"{entry['engines'][target]} {ENGINES[target][0]} {entry['version']} {formats}\n"
                  for target in sorted(entry["engines"])]
    return "".join(lines).encode()


def check_never_below(version, lowest, earlier):
    """The lowest version that this one may go back to. It is decided for each release, and it never falls."""
    lowest = Version.parse(lowest)
    require(lowest == version or lowest in earlier, "never_below: no public release has this version")
    require(all(Version.parse(entry["never_below"]) <= lowest for entry in earlier.values()),
            "never_below: lower than in an earlier release")


def _protocol(value, label):
    object_keys(value, ("subprotocol", "local_player"), label)
    require(all(isinstance(part, str) and re.fullmatch(r"[a-z0-9.]{1,64}", part) for part in value.values()),
            f"{label}: invalid")


def _commit(value, label):
    require(match(COMMIT, value), f"{label}: the full commit is needed")


def _number(value, least, label):
    require(type(value) is int and value >= least, f"{label}: invalid number")


# The three test jobs that must run on the released commit

def parse_expected_tests(data):
    """{job: {output suffix: {name, minimum}}}. A minimum is None until a real run has confirmed it."""
    value = decode(data, "expected tests")
    schema(value, ("jobs",), "expected tests")
    object_keys(value["jobs"], HOSTED, "expected tests")
    for job, runs in value["jobs"].items():
        _runs(job, runs)
        for suffix, row in runs.items():
            object_keys(row, ("name", "minimum"), f"{job}{suffix}")
            _run_name(row["name"], f"{job}{suffix}")
            if row["minimum"] is not None:
                _number(row["minimum"], 1, f"{job}{suffix}: minimum")
    return value["jobs"]


def _runs(job, runs):
    require(isinstance(runs, dict) and bool(runs) and all(re.fullmatch(r"[a-z0-9_]{0,40}", suffix) for suffix in runs),
            f"{HOSTED[job]}: no usable list of runs")


def _run_name(value, label):
    require(isinstance(value, str) and re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9 .]{0,60}", value), f"{label}: unusable name")


def hosted_result(job, answer, expected, commit):
    """Turn what GitHub says about one job into its recorded result. Not run is the same as failed."""
    title = HOSTED[job]
    require(isinstance(answer, dict), f"{title}: did not run")
    require(answer.get("result") == "success", f"{title}: failed, was cancelled or was skipped")
    outputs = answer.get("outputs")
    require(isinstance(outputs, dict), f"{title}: gave no result")
    # A run that nobody expects has no minimum, so it is refused too.
    unknown = {key for key in outputs if key.startswith("tests_")} - {
        f"tests_{kind}{suffix}" for kind in ("run", "skipped") for suffix in expected}
    require(not unknown, f"{title}: reports a run without a minimum: {', '.join(sorted(unknown))}")
    runs = {}
    for suffix, row in expected.items():
        counts = {}
        for kind in ("run", "skipped"):
            value = outputs.get(f"tests_{kind}{suffix}")
            require(isinstance(value, str) and re.fullmatch(r"[0-9]{1,6}", value),
                    f"{title}, {row['name']}: tests_{kind} is missing or not a number")
            counts[f"tests_{kind}"] = int(value)
        require(row["minimum"] is not None, f"{title}, {row['name']}: no minimum number of tests is confirmed")
        runs[suffix] = {**row, **counts}
    result = {"commit": outputs.get("commit"), "runs": runs}
    _check_hosted(job, result, commit)
    return result


def _check_hosted(job, result, commit):
    title = HOSTED[job]
    object_keys(result, ("commit", "runs"), title)
    require(result["commit"] == commit, f"{title}: ran on another commit")
    _runs(job, result["runs"])
    for row in result["runs"].values():
        object_keys(row, ("name", "minimum", "tests_run", "tests_skipped"), title)
        _run_name(row["name"], title)
        label = f"{title}, {row['name']}"
        for key, least in (("tests_run", 0), ("tests_skipped", 0), ("minimum", 1)):
            _number(row[key], least, f"{label}: {key}")
        require(row["tests_run"] >= row["minimum"],
                f"{label}: only {row['tests_run']} of at least {row['minimum']} tests ran")
        require(row["tests_skipped"] == 0, f"{label}: {row['tests_skipped']} tests were skipped")


def check_expected_tests(record, expected):
    """The record must have been judged by the runs and minimums of its own source commit."""
    require({job: {suffix: {"name": row["name"], "minimum": row["minimum"]} for suffix, row in result["runs"].items()}
             for job, result in record["hosted_tests"].items()} == expected,
            "the record has other test runs or minimums than its source commit")


def summary_of(record):
    """What a record keeps about the release before it."""
    return record and {key: record[key] for key in PREVIOUS}


# The record

def check_notes(notes, version):
    schema(notes, ("version", "never_below", *NOTES), "release notes")
    require(notes["version"] == str(version), "release/notes.json is for another version")
    for part in NOTES:
        require(isinstance(notes[part], list) and 0 < len(notes[part]) <= 40, f"release notes: {part} is empty or too long")
        require(all(_usable(line) for line in notes[part]), f"release notes: unusable line in {part}")
    lowest = notes["never_below"]
    object_keys(lowest, ("decided_for", "version", "reason"), "never_below")
    require(lowest["decided_for"] == str(version), "never_below: decided for another version. Decide it anew")
    require(_usable(lowest["reason"]), "never_below: no usable reason")
    try:
        allowed = Version.parse(lowest["version"]) <= Version.parse(str(version))
    except (TypeError, ValueError) as error:
        raise Invalid("never_below: invalid version") from error
    require(allowed, "never_below: newer than this release")


def _usable(line):
    return (isinstance(line, str) and line.isprintable() and line == line.strip() and 0 < len(line) <= 400
            and not set(line) & set("<>|"))


def encode(record):
    return (json.dumps(record, indent=2, sort_keys=True, ensure_ascii=False) + "\n").encode()


def parse(data):
    """Return the record only if it is complete, consistent and in its one written form."""
    require(len(data) <= MAX_JSON, "the release record is too large")
    record = decode(data, "release record")
    schema(record, RECORD, "release record")
    try:
        version = Version.parse(record["version"])
    except (TypeError, ValueError) as error:
        raise Invalid("release record: invalid version") from error
    require(record["channel"] == version.channel, "release record: channel does not match the version")
    _commit(record["commit"], "release record")
    for part in ("targets", "not_included"):
        require(isinstance(record[part], list) and all(match(IDENTIFIER, name) for name in record[part])
                and record[part] == sorted(set(record[part])), f"release record: invalid {part}")
    require(not set(record["targets"]) & set(record["not_included"]), "release record: a target is in both lists")
    _protocol(record["player_protocol"], "release record protocol")
    _number(record["pairing_format"], 1, "pairing format")
    _formats(record["formats"], "formats")
    object_keys(record["engines"], set(record["targets"]) & ENGINES.keys(), "engines")
    require(all(match(HEX, value) for value in record["engines"].values()), "engines: invalid checksum")
    previous = record["previous"]
    if previous is not None:
        object_keys(previous, PREVIOUS, "previous release")
        _commit(previous["commit"], "previous release")
        _protocol(previous["player_protocol"], "previous release protocol")
        try:
            older = Version.parse(previous["version"]) < version
        except (TypeError, ValueError) as error:
            raise Invalid("previous release: invalid version") from error
        require(older, "the previous release is not older")
        _number(previous["pairing_format"], 1, "previous pairing format")
        require(previous["pairing_format"] <= record["pairing_format"], "the pairing format went back to an older one")
        _formats(previous["formats"], "previous formats")
        for name, number in previous["formats"].items():
            require(number <= record["formats"].get(name, 0), f"the format of {name} went back to an older one")
    object_keys(record["hosted_tests"], HOSTED, "hosted tests")
    for job, result in record["hosted_tests"].items():
        _check_hosted(job, result, record["commit"])
    object_keys(record["main_ahead"], ("commit", "commits"), "main")
    _commit(record["main_ahead"]["commit"], "main")
    _number(record["main_ahead"]["commits"], 0, "main")
    _number(record["run"], 1, "workflow run")
    require(isinstance(record["checks"], list) and bool(record["checks"])
            and record["checks"] == sorted(CHECKS), "release record: invalid checks")
    check_notes(record["notes"], version)
    require(record["never_below"] == record["notes"]["never_below"]["version"], "release record: another never_below")
    files = record["files"]
    object_keys(files, file_names(version, record["targets"]).values(), "release files")
    for name, row in files.items():
        object_keys(row, ("sha256", "size"), name)
        require(match(HEX, row["sha256"]), f"{name}: invalid checksum")
        _number(row["size"], 1, name)
    require(encode(record) == data, "the release record is not in its written form")
    return record


def parse_old(data):
    """Only what a later release needs. The rules for new records may have changed since."""
    record = decode(data, "earlier release record")
    object_keys(record, ("version", "commit", "targets", "player_protocol", "pairing_format", "formats", "engines",
                         "never_below"),
                "earlier release record", extra=True)
    try:
        Version.parse(record["version"]), Version.parse(record["never_below"])
    except (TypeError, ValueError) as error:
        raise Invalid("earlier release record: invalid version") from error
    # A step of root reads the list that is made from these.
    _formats(record["formats"], "earlier release record")
    object_keys(record["engines"], set(record["targets"]) & ENGINES.keys(), "earlier engines")
    require(all(match(HEX, value) for value in record["engines"].values()), "earlier engines: invalid checksum")
    return record


def check_texts(record, repository=REPOSITORY):
    for text in (pull_request(record, repository), release_notes(record, repository)):
        require(len(text) <= MAX_TEXT, f"the finished text has {len(text)} characters, more than {MAX_TEXT}")


def compare_files(record, files):
    """The bytes must be exactly the recorded ones."""
    require(files.keys() == record["files"].keys(), "not exactly the files of the release record")
    for name, row in record["files"].items():
        require((sha256(files[name]), len(files[name])) == (row["sha256"], row["size"]),
                f"{name}: not the file of the release record")


# The texts

NAMES = {
    "android-play": "Android app", "cast-receiver": "Cast receiver", "cloud-backend": "Cloud: APIs and workers",
    "cloud-customer": "Cloud: customer web app", "cloud-email": "Cloud: email",
    "cloud-infrastructure": "Cloud: infrastructure", "cloud-landing": "Cloud: website",
    "cloud-management": "Cloud: management web app", "cloud-support": "Cloud: support web app",
    "cloud-telemetry": "Cloud: telemetry", "engine-container": "Player as a container image",
    "engine-linux-amd64": "Player for Linux on Intel and AMD computers (64-bit)",
    "engine-linux-arm64": "Player for Linux on ARM computers (64-bit)",
    "engine-macos-amd64": "Player for Macs with Intel processors",
    "engine-macos-arm64": "Player for Macs with Apple processors",
    "home-assistant-app": "Home Assistant app (runs the player inside Home Assistant)",
    "home-assistant-integration": "Home Assistant integration, for installation through HACS",
    "release-assets": "Checksums of these files", "stripe": "Payments", "update-feeds": "Update feeds",
}


def _list(lines):
    return "\n".join(f"- {line}" for line in lines)


def _name(target):
    return NAMES.get(target, target)


def _kind(record):
    return "preview" if record["channel"] == "preview" else "stable release"


def _together(record):
    now, previous = record["player_protocol"], record["previous"]
    if previous is None:
        return "This is the first release."
    if previous["player_protocol"] == now:
        return f"Unchanged since {previous['version']}."
    return (f"**Changed since {previous['version']}.** Update the player and the integration together: "
            "a new one does not work with an old one.")


def _protocol_text(record):
    now = record["player_protocol"]
    return f"`{now['subprotocol']}` with `Cassist-Local-Player: {now['local_player']}`. {_together(record)}"


def _going_back(record):
    previous = record["previous"]
    if previous is None:
        return ""
    if previous["pairing_format"] == record["pairing_format"]:
        return "\n\nGoing back to the previous integration keeps the pairing."
    return ("\n\nAfter this update, the previous integration no longer loads. Update again, or restore a backup from "
            "before the update.")


def _engine_back(record):
    """What happens at home if the new engine fails after the update."""
    previous, lowest = record["previous"], record["notes"]["never_below"]
    if previous is None:
        return "This is the first release, so there is no older version to go back to."
    if Version.parse(previous["version"]) < Version.parse(lowest["version"]):
        return (f"**An update from {previous['version']} or an older version cannot go back by itself.** "
                f"Cassist never goes back below {lowest['version']}: {lowest['reason']}")
    return ("If the new version does not work after the update, Cassist goes back by itself to the version that worked "
            f"before, if it could keep a copy of it, but never below {lowest['version']}: {lowest['reason']}")


def _files_table(record):
    names = {name: target for target, name in file_names(record["version"], record["targets"]).items()}
    rows = [f"| `{name}` | {_name(names[name])} | {row['size']:,} | `{row['sha256']}` |"
            for name, row in sorted(record["files"].items())]
    return "\n".join(["| File | What it is | Bytes | SHA-256 |", "| --- | --- | ---: | --- |", *rows])


def _version_text(record):
    shown = platform_versions(Version.parse(record["version"])).semver
    return f"This is version `{record['version']}`. Home Assistant shows the same version as `{shown}`."


def identity(workflow, repository=REPOSITORY):
    """Who signs: exactly this workflow file, on exactly main."""
    return f"https://github.com/{repository}/{workflow}@refs/heads/main"


def verify_command(name, repository=REPOSITORY):
    # Not --signer-workflow: gh 2.100.0 accepts a branch there whose name only begins with "main".
    return (f"gh attestation verify {name} --repo {repository} --cert-identity {identity(PUBLISH, repository)} "
            "--source-ref refs/heads/main --deny-self-hosted-runners")


def release_notes(record, repository=REPOSITORY):
    """The public text of the release."""
    notes = record["notes"]
    hacs = ("\n\nHACS cannot order the names of our previews. It may offer an older stable release as an update. "
            "Look at the version before you accept.") if record["channel"] == "preview" else ""
    # HACS shows this text before an update, so the order comes first.
    order = ("Update the player on the music computer first, then the integration in Home Assistant. Install"
             if record["previous"] else
             "Install the player on the music computer first, then the integration in Home Assistant. Use")
    return f"""**{order} the same version of both.** Other combinations are not tested.

{_version_text(record)}

{_list(notes['summary'])}

## Who it is for

{_list(notes['audience'])}

## Known limits

{_list(notes['limits'])}

## Not tested

{_list(notes['not_tested'])}

## If the update fails

{_engine_back(record)}

## Player and integration together

Protocol: {_protocol_text(record)}{_going_back(record)}{hacs}

## Files

{_files_table(record)}

## Check a download

Is the file complete? Download `{SUMS}` too and run, in the same folder:

```sh
sha256sum --check --ignore-missing {SUMS}
```

Is it from this project's approved release? This needs [GitHub CLI](https://cli.github.com) and a GitHub account:

```sh
{verify_command(INTEGRATION, repository)}
```

Built from commit `{record['commit']}`.
"""


def title(record):
    return f"Cassist {record['version']}"


def pull_title(record):
    return f"Publish {title(record)}"


def _checked(record, repository):
    checks = "\n".join(f"- Automatic tests of this exact commit passed: {CHECKS[name]}." for name in record["checks"])
    hosted = "\n".join(f"- {HOSTED[job]}, {row['name']}: {row['tests_run']} tests ran on this exact commit and passed, "
                       f"{row['tests_skipped']} were skipped. At least {row['minimum']} had to run."
                       for job, result in sorted(record["hosted_tests"].items())
                       for _, row in sorted(result["runs"].items()))
    return f"""{checks}
{hosted}
- Agents can change all of these tests without your approval. If a test was repeated, only its last result counts.
- The build succeeded: [see its log](https://github.com/{repository}/actions/runs/{record['run']}). The three files that it made have not changed since.
- Both player files carry this version and this commit, offer network control and contain the installer.
- The integration carries this version. `{SUMS}` has the checksums of the other three files.
- Player and integration use the same protocol. {_together(record)}"""


def pull_request(record, repository=REPOSITORY, *, rehearsal=False):
    """The one text from which the owner decides. It must need no other source."""
    notes, ahead = record["notes"], record["main_ahead"]
    left_out = _list(_name(target) for target in record["not_included"]) if record["not_included"] else "Nothing."
    kind = _kind(record)
    checked = "Left out, because this is a rehearsal." if rehearsal else _checked(record, repository)
    offer = ("HACS does not offer a preview by default. Users must choose it themselves."
             if record["channel"] == "preview" else "HACS offers it to every user of the integration.")
    return f"""# {pull_title(record)}?

**If you approve this pull request, these files become public for everyone.** An agent then merges it, and a workflow publishes the files. Nobody asks you again.

- **Yes:** choose "Approve" in the review. Do not merge it yourself, because then your approval does not count.
- **No, or not yet:** do nothing, or choose "Request changes". Nothing is public now.
- **Changed your mind:** request changes before the merge. After publication, the files cannot be taken back or changed. A mistake then needs a new version.

## What becomes public

A {kind}. {_version_text(record)} {offer}

{_list(notes['summary'])}

{_files_table(record)}{_going_back(record)}

## If the update fails at somebody's home

{_engine_back(record)}

## Who it is for

{_list(notes['audience'])}

## What the workflow checked itself

{checked}

## What we state

The workflow did not check these statements.

**Tested**

{_list(notes['tested'])}

**Not tested**

{_list(notes['not_tested'])}

**Known limits**

{_list(notes['limits'])}
- {OWN_ENGINE}

**Licences**

{_list(notes['licences'])}

## Not in this release

{left_out}

## What your approval covers

- It covers commit `{record['commit']}` and the files above. It is not a review of each earlier pull request in that commit. Agents merge those without your review.
- When this text was made, `main` was {ahead['commits']} commit(s) ahead of it. Those are **not included**.
- The workflow publishes only if this pull request adds nothing but the release record, you approved its last version, and the files are still the same.
- GitHub shows only after publication whether it has locked the files against changes. If it has not, the workflow reports a failure, but the files are already public.
- GitHub locks only the files and the version. The title, the notes and the mark as a preview of a public release can still be changed.
- GitHub cannot stop an account with write access from publishing by hand, without this approval. Such a release fails the check that users are given.
"""
