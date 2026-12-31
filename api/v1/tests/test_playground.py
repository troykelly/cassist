# SPDX-License-Identifier: Apache-2.0
import json
from pathlib import Path
import runpy
import unittest


HERE = Path(__file__).resolve().parent
render = runpy.run_path(str(HERE.parent / 'playground.py'))['render']


class Playground(unittest.TestCase):
    def test_all_examples_round_trip(self):
        examples = json.loads((HERE / 'exchanges.json').read_text(encoding='utf-8'))
        page = render(examples)
        data = page.split('<script type="application/json" id="examples">', 1)[1].split('</script>', 1)[0]
        self.assertEqual(json.loads(data), examples)
        self.assertIn("default-src 'none'", page)
        self.assertIn("connect-src 'none'", page)

    def test_reference_matches_the_contract(self):
        contract = json.loads((HERE.parent / 'openapi.json').read_text(encoding='utf-8'))
        data = render([]).split('<script type="application/json" id="contract">', 1)[1].split('</script>', 1)[0]
        self.assertEqual(json.loads(data), contract)

    def test_fixture_cannot_end_data_block(self):
        value = '</script><img src=x onerror=alert(1)>OPENAPI_JSON'
        self.assertNotIn(value, render([{'name': value}]))
        self.assertIn('OPENAPI_JSON', render([{'name': value}]))
