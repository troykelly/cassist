"""Compare the bundle APK's aapt2 badging with the app's literal SDK settings."""

import re
import sys
from pathlib import Path


def levels(config, badging):
    # Accept only the two literal assignments used by this app, not arbitrary Kotlin.
    expected = {}
    for key in ('minSdk', 'targetSdk'):
        rows = [line.strip() for line in config.splitlines() if re.match(rf'\s*{key}\b', line)]
        if len(rows) != 1 or not (setting := re.fullmatch(rf'{key}\s*=\s*([1-9][0-9]*)', rows[0])):
            raise ValueError
        expected[key] = setting[1]

    seen = set()
    for line in badging.splitlines():
        if line.lstrip().startswith('maxSdkVersion'):
            raise ValueError  # This app has no upper SDK limit.
        if not (field := re.match(r'\s*(sdkVersion|minSdkVersion|targetSdkVersion)\b', line)):
            continue
        key = 'targetSdk' if field[1] == 'targetSdkVersion' else 'minSdk'
        if key in seen or line != f"{field[1]}:'{expected[key]}'":
            raise ValueError
        seen.add(key)
    if seen != expected.keys():
        raise ValueError
    return expected['minSdk'], expected['targetSdk']


if __name__ == '__main__':
    try:
        app = Path(__file__).resolve().parents[1] / 'app/build.gradle.kts'
        print(*levels(app.read_text(encoding='utf-8'), sys.stdin.read()))
    except (OSError, ValueError):
        sys.exit('Unexpected release SDK levels')
