# SPDX-License-Identifier: Apache-2.0
"""Write a self-contained, synthetic v1 reference to standard output."""
import json
from pathlib import Path
import sys

HERE = Path(__file__).resolve().parent


def render(examples):
    contract = json.loads((HERE / 'openapi.json').read_text(encoding='utf-8'))
    # Keep both JSON blocks inert even if a value contains an HTML end tag.
    def inert(value):
        return json.dumps(value, separators=(',', ':')).replace('<', r'\u003c')

    template = (HERE / 'playground.html').read_text(encoding='utf-8')
    if template.count('EXCHANGES_JSON') != 1 or template.count('OPENAPI_JSON') != 1:
        raise ValueError('Expected one slot each for fixtures and the contract')
    before, after = template.split('EXCHANGES_JSON')
    return before + inert(examples) + after.replace('OPENAPI_JSON', inert(contract))


if __name__ == '__main__':
    fixtures = json.loads((HERE / 'tests/exchanges.json').read_text(encoding='utf-8'))
    sys.stdout.buffer.write(render(fixtures).encode('utf-8'))
