"""Folders and files of the player for Home Assistant's media browser."""

from __future__ import annotations

import re
from dataclasses import dataclass, field
from typing import TYPE_CHECKING

from homeassistant.components.media_player import BrowseMedia, MediaClass, MediaType
from homeassistant.core import HomeAssistant
from homeassistant.helpers.translation import async_get_translations

from ._player_types import Item, Refused, RequestFailed
from .const import DOMAIN
from .errors import browse_error, browse_refused

if TYPE_CHECKING:
    from .runtime import PlayerRuntime

NOTE_ID = f"{DOMAIN}:note"
_CHOICE = re.compile(
    rf"{DOMAIN}:([A-Za-z0-9_-]{{1,64}}):(folder|track):([A-Za-z0-9_-]{{21}}[AQgw])"
)


@dataclass(frozen=True, slots=True)
class Choice:
    """A media ID of ours. It is valid only for one run of the player."""

    instance: str = field(repr=False)
    kind: str
    id: str = field(repr=False)


def parse(media_id: str) -> Choice | None:
    """Read a media ID; None if it is not ours."""
    match = _CHOICE.fullmatch(media_id)
    return Choice(*match.groups()) if match else None


def _media_id(instance: str, kind: str, id: str) -> str:
    return f"{DOMAIN}:{instance}:{kind}:{id}"


def _child(instance: str, item: Item) -> BrowseMedia:
    folder = item.kind == "folder"
    return BrowseMedia(
        media_class=MediaClass.DIRECTORY if folder else MediaClass.MUSIC,
        media_content_id=_media_id(instance, item.kind, item.id),
        media_content_type=MediaClass.DIRECTORY if folder else MediaType.MUSIC,
        title=item.title,
        # A folder that could be played here would lose its folder sign.
        can_play=not folder,
        can_expand=folder,
    )


async def async_browse(
    hass: HomeAssistant, runtime: PlayerRuntime, media_id: str | None
) -> BrowseMedia:
    """Return one complete folder; without an ID the top of the library."""
    instance = runtime.instance
    folder = None
    if media_id:
        choice = parse(media_id)
        if choice is None or choice.kind != "folder" or choice.instance != instance:
            raise browse_error("not_found")
        folder = choice.id
    failed = None
    try:
        page, items = await runtime.browse_folder(folder)
    except RequestFailed as err:
        failed = browse_error(err.code)
    except Refused as err:
        failed = browse_refused(err)
    if failed is not None:
        raise failed from None
    if instance is None or runtime.instance != instance:
        # The player restarted meanwhile, so these identifiers mean nothing.
        raise browse_error("unavailable")

    # Sent by the server, so these two are in the server's language.
    texts = await async_get_translations(
        hass, hass.config.language, "common", {DOMAIN}
    )
    children = [_child(instance, item) for item in items]
    if page.truncated:
        children.insert(
            0,
            BrowseMedia(
                media_class=MediaClass.DIRECTORY,
                media_content_id=NOTE_ID,
                media_content_type=MediaClass.DIRECTORY,
                title=texts[f"component.{DOMAIN}.common.folder_cut"],
                can_play=False,
                can_expand=False,
            ),
        )
    title = page.title
    if title is None:
        title = texts[f"component.{DOMAIN}.common.library_root"]
    return BrowseMedia(
        media_class=MediaClass.DIRECTORY,
        media_content_id=_media_id(instance, "folder", page.id),
        media_content_type=MediaClass.DIRECTORY,
        title=title,
        can_play=any(item.kind == "track" for item in items),
        can_expand=True,
        children=children,
        # A list. "directory" would give tiles.
        children_media_class=MediaClass.MUSIC,
    )
