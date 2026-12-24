"""The whole integration on a real Core, against the fake engine.

Core's own loader, flows, repairs, registries and storage run here, with the
real manifest. Nothing between our modules is replaced; only the runtime's
clock is moved by the test. The engine is still the fake one, so this proves
nothing about the real engine, a browser or the frontend.
"""

import asyncio
import base64
import copy
import json
import logging
import tempfile
import time
import unittest
from pathlib import Path
from unittest.mock import patch

from homeassistant import bootstrap, loader
from homeassistant.auth import auth_manager_from_config
from homeassistant.config_entries import (
    SOURCE_RECONFIGURE,
    SOURCE_USER,
    ConfigEntries,
    ConfigEntry,
    ConfigEntryState,
)
from homeassistant.core import Context, HomeAssistant
from homeassistant.data_entry_flow import FlowResultType
from homeassistant.exceptions import HomeAssistantError, ServiceNotSupported
from homeassistant.helpers import device_registry as dr
from homeassistant.helpers import entity_registry as er
from homeassistant.helpers import issue_registry as ir
from homeassistant.setup import async_setup_component

from custom_components.cassist import _router_runtime, client, runtime
from custom_components.cassist._words import note_check
from custom_components.cassist.const import DOMAIN
from custom_components.cassist.runtime import Access
from custom_components.cassist.tests.fake_engine import HOLD
from custom_components.cassist.tests.fake_router import (
    EXAMPLES,
    LISTS,
    LOSE,
    FakeRouter,
    example,
)
from custom_components.cassist.tests.runtime_fixture import DAY, FakeTime

PLAYER = "media_player.synthetic_kitchen"
STATUS = "sensor.cassist_status"  # Core names it when the first Cassist is added
ROOM_STATUS = "sensor.synthetic_kitchen_status"
INPUT = "in-player-1"


class WholeCase(unittest.IsolatedAsyncioTestCase):
    """One Core and one engine, and what people do with them.

    test_real_engine.py runs the same tests against the real player. Whatever
    only the fake one can do is a method here, so that it can be replaced.
    """

    async def asyncSetUp(self):
        self.config = self.enterContext(tempfile.TemporaryDirectory())
        self.engine = await self.enterAsyncContext(self.make_engine())
        self.codes = []
        self.logged = []
        handler = logging.Handler()
        handler.emit = lambda record: self.logged.append(handler.format(record))
        logger = logging.getLogger(f"custom_components.{DOMAIN}")
        level = logger.level
        logger.addHandler(handler)
        logger.setLevel(logging.DEBUG)
        self.addCleanup(logger.setLevel, level)
        self.addCleanup(logger.removeHandler, handler)
        real = runtime.Surroundings
        self.enterContext(patch.object(runtime, "Surroundings", lambda *_: real(
            lambda: self.time.now, self.time.call_later, lambda: self.time.wall, lambda: 0.0)))
        self.hass = None
        self.addAsyncCleanup(self.stop)
        await self.boot()

    # The engine

    def make_engine(self):
        engine, lists = FakeRouter(), copy.deepcopy(example("A player, a studio line, a bus, a group"))
        for source in lists["inputs"]:
            if source["id"] == INPUT:
                source["state"] = "stopped"
                source["player"].pop("track", None)
        engine.set(**{name: lists[name] for name in LISTS})
        page = next(case["body"] for case in EXAMPLES["browse"]["answer"]["valid"])
        engine.pages[None, None] = page | {"nextCursor": None}
        return engine

    async def engine_leaves(self):
        """From now on nobody gets through."""
        self.engine.upgrade = "503"
        await self.engine.drop()

    async def engine_returns(self):
        self.engine.upgrade = "accept"

    async def pairings_are_removed(self):
        await self.engine.restart(keep_pairings=False)

    def assert_accepted(self, number):
        """The engine made this many pairings, each from a code of its own."""
        self.assertEqual(len(self.codes) - len(self.engine._grants), number)
        self.assertEqual(len(self.engine._tokens), number)

    def assert_upgrades(self, number):
        self.assertEqual(self.engine.upgrades, number)

    # Home Assistant

    async def boot(self):
        """Start Core on the same directory, without its web server."""
        self.time = FakeTime()
        self.time.wall = time.time()
        self.hass = hass = HomeAssistant(self.config)
        hass.config.skip_pip = True
        loader.async_setup(hass)
        hass.config_entries = ConfigEntries(hass, {})
        await bootstrap.async_load_base_functionality(hass)
        hass.auth = await auth_manager_from_config(hass, [], [])
        self.assertTrue(await async_setup_component(hass, "repairs", {}))
        self.assertTrue(await async_setup_component(hass, DOMAIN, {}))
        # The same person before and after a restart; the first one is the owner.
        self.person = (await hass.auth.async_get_owner()
                       or await hass.auth.async_create_user("Synthetic person"))

    async def stop(self):
        if self.hass is not None:
            hass, self.hass = self.hass, None
            await hass.async_stop(force=True)
            await self.engine.until(lambda: self.engine.connections == 0)

    async def core_saves(self):
        """Let Core write its entries now; it plans that for a second later.

        Only what Core has planned is written, so an entry that it forgot to
        save stays unsaved here too.
        """
        await self.hass.config_entries._store._async_handle_write_data()

    async def restart(self):
        await self.stop()
        await self.boot()

    async def until(self, condition):
        """Wait for loopback work, never for time to pass."""
        async with asyncio.timeout(5):
            while not condition():
                await asyncio.sleep(0)

    async def saved_by_core(self, entry):
        """Core writes about a second after it was asked to; allow for that."""
        path = Path(self.config, ".storage", "core.config_entries")
        async with asyncio.timeout(5):
            while not path.exists() or entry.data["pairing"] not in path.read_text(encoding="utf-8"):
                await asyncio.sleep(0.05)

    def state(self, entity_id=PLAYER):
        return state.state if (state := self.hass.states.get(entity_id)) else None

    async def shows(self, status):
        try:
            await self.until(lambda: self.state(STATUS) == status)
        except TimeoutError:
            entries = [(entry.state, "pairing" in entry.data and entry.data["pairing"] in self.stored()["pairings"])
                       for entry in self.hass.config_entries.async_entries(DOMAIN)]
            self.fail(f"{status!r} expected, not {self.state(STATUS)!r}; (entry, has its token): {entries}")

    def stored(self):
        path = Path(self.config, ".storage", "cassist.pairings")
        return json.loads(path.read_text(encoding="utf-8"))["data"]

    def issues(self):
        return {issue.translation_key: issue for issue in ir.async_get(self.hass).issues.values()
                if issue.domain == DOMAIN and issue.active}

    # The pairing window

    async def start_flow(self, entry=None):
        context = {"source": SOURCE_USER} if entry is None else {
            "source": SOURCE_RECONFIGURE, "entry_id": entry.entry_id}
        return await self.hass.config_entries.flow.async_init(DOMAIN, context=context)

    async def submit(self, flow_id):
        """Fill in the form, and follow the progress like the frontend."""
        flows = self.hass.config_entries.flow
        self.codes.append(self.engine.code())
        result = await flows.async_configure(
            flow_id, {"address": self.engine.origin, "code": self.codes[-1]})
        if result["type"] is FlowResultType.SHOW_PROGRESS:
            await self.hass.async_block_till_done()
            result = await flows.async_configure(flow_id)
        await self.hass.async_block_till_done()
        return result

    async def pair(self):
        form = await self.start_flow()
        self.assertEqual(form["step_id"], "user")
        result = await self.submit(form["flow_id"])
        self.assertIs(result["type"], FlowResultType.CREATE_ENTRY)
        await self.shows("working")
        return result["result"]

    async def fix(self, kind):
        """Open a repair and select its button."""
        data = self.hass.data["repairs"]
        flows = data["flow_manager"] if isinstance(data, dict) else data.flow_manager
        form = await flows.async_init(DOMAIN, context={"issue_id": self.issues()[kind].issue_id})
        self.assertEqual(form["step_id"], "confirm")
        result = await flows.async_configure(form["flow_id"], {})
        await self.hass.async_block_till_done()
        return result

    # The player

    async def call(self, service, *, person=True, response=False, **data):
        context = Context(user_id=self.person.id) if person else Context()
        return await self.hass.services.async_call(
            "media_player", service, {"entity_id": PLAYER, **data}, blocking=True,
            context=context, return_response=response)

    async def refused(self, key, service, **options):
        with self.assertRaises(HomeAssistantError) as failure:
            await self.call(service, **options)
        self.assertEqual(failure.exception.translation_key, key)

    def sent(self):
        """What the engine was asked to do: the words of each button, or the kind of the change."""
        found = []
        for operation, body in self.engine.requests:
            changes = body["changes"] if operation == "apply" else [{"kind": operation, **body}]
            found.extend(change.get("action", change["kind"]) for change in changes)
        return found

    async def player(self, **changes):
        """The input of the kitchen changes."""
        now = self.engine.lists["inputs"][INPUT]
        inside = now["player"] | changes.pop("player", {})
        await self.engine.show(inputs=[now | changes | {"player": inside}])

    async def play(self):
        await self.player(state="playing", player={"track": {
            "trackInstance": 1, "title": "Synthetic song", "positionMs": 1000, "sampleAgeMs": 0, "durationMs": 90_000}})
        await self.until(lambda: self.state() == "playing")


class EndToEndTest(WholeCase):
    async def test_pair_browse_and_play(self):
        entry = await self.pair()
        self.assertEqual(entry.unique_id, self.engine.pin)
        self.assertEqual(self.state(), "idle")
        root = (await self.call("browse_media", response=True))[PLAYER].as_dict()
        self.assertEqual(root["title"], "Synthetic album")
        track = next(child for child in root["children"] if child["can_play"])
        choice = {"media_content_id": track["media_content_id"], "media_content_type": "music"}
        await self.refused("automation_cannot_choose", "play_media", person=False, **choice)
        self.assertEqual(self.sent(), [])
        await self.call("play_media", **choice)
        id = track["media_content_id"].rpartition(":")[2]
        (operation, body), = self.engine.requests
        change = body["changes"][0] if operation == "apply" else body
        self.assertEqual((change["source"], change["output"]), ({"id": id}, "out-kitchen"))
        await self.play()

        # Only the pairing file holds the token, and nothing holds the code.
        await self.stop()
        grant = json.loads(base64.urlsafe_b64decode(self.codes[0] + "=="))["grant"]
        token, = self.engine._tokens
        for path in Path(self.config).rglob("*"):
            if path.is_file():
                text = path.read_text(encoding="utf-8", errors="replace")
                self.assertFalse(grant in text or self.codes[0] in text, path.name)
                self.assertEqual(token in text, path.name == "cassist.pairings", path.name)
        for secret in (grant, token, self.codes[0], self.engine.pin, self.engine.origin,
                       track["title"], id):
            self.assertNotIn(secret, "\n".join(self.logged))

    async def test_a_lost_answer_is_found_after_the_break(self):
        """The connection ends while the engine works. Nothing is done twice, and nobody must ask."""
        await self.pair()
        await self.play()
        self.engine.answer(LOSE)
        press = self.hass.async_create_task(self.call("media_next_track"))
        await self.until(lambda: self.sent() == ["next"])
        await self.engine.drop()
        await self.shows("reconnecting")
        self.time.advance(2)
        await press
        await self.shows("working")
        self.assertEqual(len(self.engine.done), 1)

    def link_of(self, entry):
        return dr.async_get(self.hass).async_get_device({(DOMAIN, entry.unique_id)}).configuration_url

    async def test_another_device_at_the_saved_address_is_never_called_right(self):
        """The router gave the address away. Whoever has it now may show a page that asks for the code."""
        entry = await self.pair()
        await self.until(lambda: self.link_of(entry) == self.engine.origin)
        flows, form = self.hass.config_entries.flow, None

        async def pair_again():
            nonlocal form
            if form is not None:
                flows.async_abort(form["flow_id"])
            form = await flows.async_init(DOMAIN, context={"source": SOURCE_RECONFIGURE, "entry_id": entry.entry_id})
            (address,) = [(key.description or {}).get("suggested_value") for key in form["data_schema"].schema if key == "address"]
            return form["errors"], form["description_placeholders"]["address"], address

        self.assertEqual(await pair_again(), ({}, self.engine.origin, self.engine.origin))
        async with FakeRouter() as other:  # with a key of its own
            self.engine._server.close()
            await self.engine.drop()
            port = int(self.engine.origin.rpartition(":")[2])
            stranger = await asyncio.start_server(other._accept, "127.0.0.1", port, ssl=other._context)
            runtime = entry.runtime_data
            await self.until(lambda: runtime.access is Access.WAITING)
            runtime._cancel("retry")
            runtime._start_attempt()
            await self.until(lambda: runtime.access is Access.NOT_CONFIRMED)
            self.assertEqual((other.upgrades, other.pairings), (0, 0))
            errors, shown, filled = await pair_again()
            self.assertEqual((errors, shown), ({"base": "stranger"}, "the one that Cassist showed after the installation"))
            self.assertEqual((filled, form["description_placeholders"]["stranger"]), (None, self.engine.origin))
            self.assertNotIn(self.engine.origin, form["description_placeholders"]["page"])
            self.assertIsNone(self.link_of(entry))
            stranger.close()

    async def test_the_link_goes_also_when_only_the_window_meets_a_stranger(self):
        """The pairing was removed, so Home Assistant itself does not connect any more."""
        entry = await self.pair()
        await self.until(lambda: self.link_of(entry) == self.engine.origin)
        self.engine.upgrade = "401"
        await self.engine.drop()
        await self.until(lambda: entry.runtime_data.access is Access.WAITING)
        self.time.advance(3)
        await self.until(lambda: entry.runtime_data.access is Access.REMOVED)
        self.assertEqual(self.link_of(entry), self.engine.origin)  # it refused, and proved who it is
        flows = self.hass.config_entries.flow
        await self.until(lambda: flows.async_progress_by_handler(DOMAIN))
        (form,) = flows.async_progress_by_handler(DOMAIN)
        with patch.object(client, "open_pinned", side_effect=client.IdentityMismatch):
            await flows.async_configure(form["flow_id"], {"address": self.engine.origin, "code": self.engine.code()})
            await self.until(lambda: self.link_of(entry) is None)

    async def test_the_link_of_the_last_session_is_not_taken_over(self):
        """After a restart, another device can have the address."""
        entry = await self.pair()
        await self.until(lambda: self.link_of(entry) == self.engine.origin)
        self.engine.upgrade = "hang"
        self.hass.data.pop("cassist_checked")
        await self.hass.config_entries.async_reload(entry.entry_id)
        self.assertIsNone(self.link_of(entry))
        self.engine.upgrade = "accept"

    async def test_the_old_link_goes_also_without_the_saved_pairing(self):
        """The address is still filled in, but not linked and not called right."""
        entry = await self.pair()
        await self.until(lambda: self.link_of(entry) == self.engine.origin)
        self.hass.data.pop("cassist_checked")
        with patch.object(runtime.PairingFile, "pairing", return_value=None):
            await self.hass.config_entries.async_reload(entry.entry_id)
            self.assertEqual(entry.error_reason_translation_key, "pairing_missing")
            self.assertIsNone(self.link_of(entry))
            flows = self.hass.config_entries.flow
            await self.until(lambda: flows.async_progress_by_handler(DOMAIN))
            form = await flows.async_configure(flows.async_progress_by_handler(DOMAIN)[0]["flow_id"])
        (filled,) = [(key.description or {}).get("suggested_value") for key in form["data_schema"].schema if key == "address"]
        self.assertEqual((filled, form["description_placeholders"]["page"]), (self.engine.origin, "Cassist's web page"))

    async def test_a_try_at_a_new_address_does_not_move_the_link(self):
        """Cassist answers there too, but the code is refused, so everything stays as it was."""
        entry = await self.pair()
        await self.until(lambda: self.link_of(entry) == self.engine.origin)
        note_check(self.hass, entry, entry.unique_id, "https://127.0.0.1:1", True)
        self.assertEqual(self.link_of(entry), self.engine.origin)

    async def test_devices(self):
        entry = await self.pair()
        devices = {device.name: device for device in dr.async_entries_for_config_entry(dr.async_get(self.hass), entry.entry_id)}
        self.assertEqual(devices.keys(), {entry.title, "Synthetic kitchen", "Synthetic bath", "Synthetic downstairs"})
        engine = devices.pop(entry.title)
        self.assertEqual({device.via_device_id for device in devices.values()}, {engine.id})
        await self.until(lambda: self.link_of(entry) == self.engine.origin)
        kinds = {name: sorted(e.domain for e in er.async_entries_for_device(er.async_get(self.hass), device.id))
                 for name, device in devices.items()}
        room = ["binary_sensor", "button", "media_player", "sensor"]
        self.assertEqual(kinds, {"Synthetic kitchen": room, "Synthetic bath": room, "Synthetic downstairs": ["media_player"]})

    async def test_the_entities_from_before_there_were_rooms_go_and_nothing_else(self):
        """Nothing would ever give them a state again."""
        entry = await self.pair()
        registry = er.async_get(self.hass)
        kept = {one.entity_id for one in er.async_entries_for_config_entry(registry, entry.entry_id)}
        for platform, key in (("media_player", "player"), ("button", "cancel_copy"), ("sensor", "approval_ends")):
            registry.async_get_or_create(platform, DOMAIN, f"{entry.unique_id}_{key}", config_entry=entry)
        # A room of the engine may have such an ID as well. It has a device of its own.
        room = dr.async_get(self.hass).async_get_or_create(
            config_entry_id=entry.entry_id, identifiers={(DOMAIN, f"{entry.unique_id}_approval_ends")}, name="Synthetic")
        registry.async_update_entity(registry.async_get_entity_id("sensor", DOMAIN, f"{entry.unique_id}_approval_ends"), device_id=room.id)
        kept.add(registry.async_get_entity_id("sensor", DOMAIN, f"{entry.unique_id}_approval_ends"))
        registry.async_get_or_create("sensor", DOMAIN, f"{entry.unique_id}_approval_ends_2", config_entry=entry)
        kept.add(registry.async_get_entity_id("sensor", DOMAIN, f"{entry.unique_id}_approval_ends_2"))
        # The same name at another Cassist, which is not set up now.
        other = registry.async_get_or_create("media_player", DOMAIN, "another_player").entity_id
        self.assertTrue(await self.hass.config_entries.async_reload(entry.entry_id))
        await self.shows("working")
        self.assertEqual({one.entity_id for one in er.async_entries_for_config_entry(registry, entry.entry_id)}, kept)
        self.assertIsNotNone(registry.async_get(other))

    async def test_the_first_end_date_passes_and_nothing_happens(self):
        """The engine moves the end while the pairing is used, and tells nobody."""
        entry = await self.pair()
        await self.core_saves()
        first = self.stored()["pairings"][entry.data["pairing"]]["expires"]
        self.time.wall = first + DAY
        self.time.advance(DAY)
        await self.hass.async_block_till_done()
        self.assertEqual((self.state(STATUS), self.issues(), self.hass.config_entries.flow.async_progress()), ("working", {}, []))
        # Neither does it keep anybody from connecting again, now that it is long over.
        await self.engine.drop()
        await self.shows("reconnecting")
        self.time.advance(3)
        await self.shows("working")
        await self.call("media_stop")
        self.assertEqual((self.issues(), self.hass.config_entries.flow.async_progress()), ({}, []))

    async def test_view_only(self):
        self.engine.right = "read"
        form = await self.start_flow()
        await self.submit(form["flow_id"])
        await self.shows("view_only")
        with self.assertRaises(ServiceNotSupported):
            await self.call("media_stop")
        self.assertEqual(self.sent(), [])

    async def test_the_engine_restarts(self):
        await self.pair()
        root = (await self.call("browse_media", response=True))[PLAYER].as_dict()
        passing = [c["media_content_id"] for c in root["children"] if self.engine.instance in c["media_content_id"]]
        await self.engine.restart()
        await self.shows("reconnecting")
        self.assertEqual(self.state(), "unavailable")
        self.time.advance(2)
        await self.shows("working")
        self.assertEqual(self.state(), "idle")
        await self.refused("item_gone", "play_media", media_content_id=passing[0],
                           media_content_type="music")
        self.assertEqual(self.sent(), [])
        self.assert_upgrades(3)

    async def test_a_day_without_the_player_raises_a_repair(self):
        entry = await self.pair()
        await self.core_saves()
        await self.engine_leaves()
        await self.shows("reconnecting")

        async def failed_attempt():
            """One planned attempt that does not get through."""
            before = self.engine.upgrades
            self.time.advance(120)
            await self.until(lambda: self.engine.upgrades > before)
            await self.until(lambda: "retry" in entry.runtime_data._timers)

        self.time.wall += DAY // 2
        await failed_attempt()
        self.assertEqual(self.issues(), {})
        await self.until(lambda: entry.runtime_data._silent_saved)
        # A restart in between does not start the day again.
        away = self.time.wall
        await self.hass.async_block_till_done()
        await self.restart()
        self.time.wall = away + DAY // 2 + 120
        entry = self.hass.config_entries.async_get_entry(entry.entry_id)
        await self.until(lambda: "retry" in entry.runtime_data._timers)
        await failed_attempt()
        self.assertEqual(self.issues().keys(), {"no_connection"})
        self.assertFalse(self.issues()["no_connection"].is_fixable)
        self.assertEqual(self.state(STATUS), "reconnecting")
        # It goes away by itself, and only when the connection works.
        await self.engine_returns()
        self.time.advance(120)
        await self.until(lambda: self.issues() == {})
        self.assertIn(self.state(), ("idle", "playing"))

    async def test_a_removed_pairing_is_replaced_and_the_entities_stay(self):
        entry = await self.pair()
        old, = self.stored()["pairings"]
        kept = {e.id for e in er.async_entries_for_config_entry(er.async_get(self.hass), entry.entry_id)}
        await self.pairings_are_removed()
        await self.shows("reconnecting")
        self.time.advance(2)
        await self.shows("pair_again")
        await self.until(self.hass.config_entries.flow.async_progress)
        window, = self.hass.config_entries.flow.async_progress()
        self.assertEqual(window["step_id"], "reauth_removed")
        upgrades = self.engine.upgrades
        self.time.advance(3600)
        self.assertEqual(self.engine.upgrades, upgrades)  # only a person goes on

        result = await self.submit(window["flow_id"])
        self.assertEqual(result["reason"], "reauth_successful")
        await self.shows("working")
        self.assertEqual(
            {e.id for e in er.async_entries_for_config_entry(er.async_get(self.hass), entry.entry_id)}, kept)
        await self.core_saves()
        self.time.advance(60)
        await self.until(lambda: old not in self.stored()["pairings"])
        self.assertEqual(self.stored()["pairings"].keys(), {entry.data["pairing"]})

    # Windows that keep Core from asking for a new code

    def asked(self):
        return [flow["step_id"] for flow in self.hass.config_entries.flow.async_progress()]

    async def wait(self, seconds):
        self.time.advance(seconds)
        await self.hass.async_block_till_done()

    async def access_ends(self):
        await self.pairings_are_removed()
        await self.shows("reconnecting")
        self.time.advance(2)
        await self.shows("pair_again")
        await self.hass.async_block_till_done()

    async def close(self, window):
        self.hass.config_entries.flow.async_abort(window["flow_id"])
        await self.hass.async_block_till_done()

    async def test_a_closed_window_does_not_hide_that_access_ended(self):
        entry = await self.pair()
        form = await self.start_flow(entry)
        await self.access_ends()
        self.assertEqual(self.asked(), ["reconfigure"])  # Core allows no other window
        await self.wait(10)
        await self.close(form)
        self.assertEqual(self.asked(), ["reauth_removed"])
        # Core has asked, so a window that is opened now is in nobody's way.
        await self.wait(280)
        later = await self.start_flow(entry)
        await self.wait(3600)
        self.assertEqual(sorted(self.asked()), ["reauth_removed", "reconfigure"])
        self.assertEqual((await self.submit(later["flow_id"]))["reason"], "reconfigure_successful")
        await self.shows("working")
        # While access works, a closed window asks for nothing.
        for flow in self.hass.config_entries.flow.async_progress():
            await self.close(flow)
        await self.close(await self.start_flow(entry))
        self.assertEqual(self.asked(), [])

    async def test_a_window_opened_later_gets_its_own_time(self):
        entry = await self.pair()
        await self.start_flow(entry)
        await self.access_ends()
        await self.wait(290)
        later = await self.start_flow(entry)
        await self.wait(10)
        self.assertEqual([flow["flow_id"] for flow in self.hass.config_entries.flow.async_progress()], [later["flow_id"]])
        await self.wait(299)
        self.assertEqual(self.asked(), ["reconfigure"])
        await self.wait(1)  # it was left as well
        self.assertEqual(self.asked(), ["reauth_removed"])
        window, = self.hass.config_entries.flow.async_progress()
        await self.close(window)  # somebody does not want to be asked
        await self.wait(3600)
        self.assertEqual(self.asked(), [])

    async def test_a_request_that_was_dismissed_does_not_come_back(self):
        entry = await self.pair()
        form = await self.start_flow(entry)
        await self.access_ends()
        await self.wait(10)
        await self.close(form)
        window, = self.hass.config_entries.flow.async_progress()
        self.assertEqual(window["step_id"], "reauth_removed")
        await self.close(window)
        await self.wait(3600)
        self.assertEqual(self.asked(), [])

    async def test_closing_one_window_gives_the_others_no_more_time(self):
        entry = await self.pair()
        first = await self.start_flow(entry)
        await self.start_flow(entry)
        await self.access_ends()
        await self.wait(100)
        await self.close(first)
        self.assertEqual(self.asked(), ["reconfigure"])
        await self.wait(199)
        self.assertEqual(self.asked(), ["reconfigure"])
        await self.wait(1)
        self.assertEqual(self.asked(), ["reauth_removed"])

    async def test_the_time_of_a_later_window_begins_when_the_first_one_closes(self):
        entry = await self.pair()
        first = await self.start_flow(entry)
        await self.access_ends()
        await self.wait(50)
        await self.start_flow(entry)
        await self.wait(50)
        await self.close(first)
        await self.wait(299)
        self.assertEqual(self.asked(), ["reconfigure"])
        await self.wait(1)
        self.assertEqual(self.asked(), ["reauth_removed"])

    async def test_a_window_that_brought_access_back_asks_for_nothing(self):
        entry = await self.pair()
        form = await self.start_flow(entry)
        await self.access_ends()
        with patch.object(ConfigEntry, "async_start_reauth") as ask:
            self.assertEqual((await self.submit(form["flow_id"]))["reason"], "reconfigure_successful")
            await self.shows("working")
        ask.assert_not_called()

    async def test_a_window_with_a_code_in_use_is_not_closed(self):
        entry = await self.pair()
        form = await self.start_flow(entry)
        await self.access_ends()
        flows, answer = self.hass.config_entries.flow, asyncio.Event()

        async def refused(*_):
            await answer.wait()
            raise client.PairingRejected

        with patch.object(client, "pair", refused):
            self.codes.append(self.engine.code())
            await flows.async_configure(form["flow_id"], {"address": self.engine.origin, "code": self.codes[-1]})
            self.time.advance(300)
            self.assertEqual(self.asked(), ["pairing"])
            answer.set()
            await self.hass.async_block_till_done()
            await flows.async_configure(form["flow_id"])
        self.codes.pop()  # it was never sent
        self.assertEqual(self.asked(), ["reconfigure"])
        await self.wait(300)
        self.assertEqual(self.asked(), ["reauth_removed"])

    async def test_a_lost_pairing_leaves_a_repair_until_it_is_done(self):
        self.engine.pairing = "lose_reply"
        form = await self.start_flow()
        result = await self.submit(form["flow_id"])
        self.assertEqual((result["type"], result["reason"]), (FlowResultType.ABORT, "pairing_uncertain"))
        self.assertEqual(self.issues().keys(), {"pairing_uncertain"})
        await self.restart()
        self.engine.pairing = "accept"
        await self.start_flow()  # loads Cassist, as after "Add integration"
        self.assertEqual(self.issues().keys(), {"pairing_uncertain"})
        self.assertIs((await self.fix("pairing_uncertain"))["type"], FlowResultType.CREATE_ENTRY)
        self.assertEqual((self.issues(), self.stored()["attempts"]), ({}, {}))
        await self.restart()
        await self.start_flow()
        self.assertEqual(self.issues(), {})
        self.assertEqual(self.engine.pairings, 1)  # the code was sent once

    async def test_a_window_to_pair_again_that_was_left_makes_way(self):
        entry = await self.pair()
        flows = self.hass.config_entries.flow
        await flows.async_init(DOMAIN, context={"source": SOURCE_RECONFIGURE, "entry_id": entry.entry_id})
        left, = flows.async_progress()
        self.assertEqual(left["step_id"], "reconfigure")  # and now nobody touches it
        await self.pairings_are_removed()  # what the end looks like from here
        await self.shows("reconnecting")
        self.time.advance(2)
        await self.shows("pair_again")
        await self.hass.async_block_till_done()
        self.time.advance(299)
        await self.hass.async_block_till_done()
        self.assertEqual([flow["flow_id"] for flow in flows.async_progress()], [left["flow_id"]])
        self.time.advance(1)
        await self.hass.async_block_till_done()
        window, = flows.async_progress()
        self.assertEqual(window["step_id"], "reauth_removed")
        self.assertEqual(entry.runtime_data.access, runtime.Access.REMOVED)

    async def test_removing_the_player_deletes_its_token(self):
        entry = await self.pair()
        self.assertEqual(len(self.stored()["pairings"]), 1)
        await self.hass.config_entries.async_remove(entry.entry_id)
        await self.hass.async_block_till_done()
        self.assertEqual((self.stored()["pairings"], self.stored()["attempts"]), ({}, {}))
        await self.engine.until(lambda: self.engine.connections == 0)
        self.assertIsNone(er.async_get(self.hass).async_get(PLAYER))
        self.assertIs(entry.state, ConfigEntryState.NOT_LOADED)
        self.assertEqual(self.issues(), {})


class VolumeTest(WholeCase):
    def level(self):
        return self.hass.states.get(PLAYER).attributes.get("volume_level")

    async def test_the_slider_and_the_steps(self):
        await self.pair()
        self.assertEqual((self.state(), self.level()), ("idle", 0.4))
        await self.call("volume_set", volume_level=0.3)
        self.time.advance(_router_runtime.VOLUME_SECONDS)
        # Two quick steps, before the player has told of anything.
        for _ in range(2):
            await self.call("volume_down", person=False)
            self.time.advance(_router_runtime.VOLUME_SECONDS)
        self.assertEqual([body["percent"] for _, body in self.engine.requests], [30, 20, 10])
        await self.engine.show(outputs=[self.engine.lists["outputs"]["out-kitchen"] | {"volume": 10}])
        await self.until(lambda: self.level() == 0.1)


class PreparingTest(WholeCase):
    """A book that must be copied first."""

    async def copy(self, stage, percent=None, state="stopped"):
        await self.player(state=state, player={"preparing": stage and {
            "id": "b-1", "title": "Synthetic book", "state": stage, "percent": percent, "error": None}})

    async def says(self, status):
        await self.until(lambda: self.state(ROOM_STATUS) == status)

    async def test_a_book_starts_by_itself_or_waits_for_a_person(self):
        await self.pair()
        await self.copy("copying", 0)
        await self.says("copying")
        self.assertEqual(self.state(), "buffering")
        self.assertEqual(self.hass.states.get(PLAYER).attributes["media_title"], "Synthetic book")
        # A doorbell automation pauses. Core must pass it on, although nothing plays.
        await self.call("media_pause", person=False)
        self.assertEqual(self.sent(), ["pause"])
        await self.copy("held", 60)
        await self.says("copy_held")
        self.assertEqual(self.state(), "idle")
        await self.copy("ready")
        await self.says("copy_ready")
        await self.refused("automation_cannot_choose", "media_play", person=False)
        await self.call("media_play")
        sent = self.engine.requests[-1][1]
        self.assertEqual((sent["input"], sent["action"], sent["source"]), (INPUT, "play", {"id": "b-1"}))
        await self.copy(None)
        await self.play()
        await self.says("not_checked")  # nobody has measured this speaker
        for secret in ("Synthetic book", "b-1"):
            self.assertNotIn(secret, "\n".join(self.logged))

    async def test_the_doorbell_rings_while_the_player_looks_for_the_book(self):
        """A slow music server: the choice itself has no answer yet."""
        await self.pair()
        root = (await self.call("browse_media", response=True))[PLAYER].as_dict()
        choice = {"media_content_id": next(c for c in root["children"] if c["can_play"])["media_content_id"], "media_content_type": "music"}
        self.engine.answer(HOLD)
        play = self.hass.async_create_task(self.call("play_media", **choice))
        await self.until(lambda: self.sent() == ["playHere"])
        # It is sent at once and names the room; the engine carries out one after the other.
        await self.call("media_pause", person=False)
        self.assertFalse(play.done())
        self.assertEqual((self.sent(), self.engine.requests[-1][1]["output"]), (["playHere", "pause"], "out-kitchen"))
        await self.engine.release()
        await play

    async def test_a_person_changes_their_mind(self):
        await self.pair()
        button = "button.synthetic_kitchen_cancel_copy"
        self.assertEqual(self.state(button), "unavailable")
        await self.copy("copying", 5)
        await self.until(lambda: self.state(button) != "unavailable")
        await self.hass.services.async_call(
            "button", "press", {"entity_id": button}, blocking=True, context=Context(user_id=self.person.id))
        await self.copy(None)
        await self.until(lambda: self.state(button) == "unavailable")
        self.assertEqual((self.state(), self.state(button)), ("idle", "unavailable"))
        self.assertEqual(self.sent(), ["cancel_preparing"])


if __name__ == "__main__":
    unittest.main()
