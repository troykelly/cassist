# Cast speaker group provisioning: public API feasibility

**Decision for [#21](https://github.com/troykelly/cassist/issues/21), 2026-12-17 UTC:**
Persistent Google Cast speaker group creation and membership edits are unsupported
in cassist. The Google Home app documents both; the public developer surfaces
reviewed below do not document a contract for a third-party app to perform those
operations and produce or update a named Cast playback target. This is a
research decision, not an implementation commitment or a claim that Google has
no internal implementation. [#18](https://github.com/troykelly/cassist/issues/18)
separately owns discovery, targeting, status, membership visibility and controls
where supported. Neither decision proves a playback capability on hardware.

## Public evidence and limits

| Surface | Documented operation and actor | What it does not establish |
| --- | --- | --- |
| [Google Home app preset groups](https://support.google.com/googlehome/answer/7174267?hl=en&co=GENIE.Platform%3DAndroid) and [home roles](https://support.google.com/googlehome/answer/9155535?hl=en) | The person uses Google Home on a phone or tablet signed into the Google Account linked to the devices to create a named preset or add/remove its members. Chrome can cast audio but does not support creating the preset. Google documents full home/device settings for Admins and for Members granted Settings access in general. Editing a preset during playback stops playback on the group and all its audio devices. | The roles table does not define a preset-specific permission matrix, including whether Settings access always suffices. LAN reachability, Cast sender access and cassist authorization do not establish Google Home mutation authority. The first-party UI is not a third-party API. |
| [Cast SDK overview](https://developers.google.com/cast/docs/overview) and [API reference index](https://developers.google.com/cast/docs/reference) | Public Android, iOS and Web sender and receiver surfaces describe Cast discovery/sessions, playback and receiver apps. Android's [`CastDevice.CAPABILITY_MULTIZONE_GROUP`](https://developers.google.com/android/reference/com/google/android/gms/cast/CastDevice#CAPABILITY_MULTIZONE_GROUP) identifies a group route. | A group route flag is neither an authoritative membership roster nor permission to create or change the preset behind the route. No persistent preset mutation operation or third-party role for it was found in these references. |
| [Cast SDK Android Output Switcher](https://developers.google.com/cast/docs/android_sender/output_switcher) and [Google Home multi-room playback](https://support.google.com/googlehome/answer/10012636?hl=en) | For the Android sender path, Google documents Android 13+, AndroidX, Cast Sender SDK 21.2.0+ and media notifications. The user selects another offered Cast device in the system Output Switcher during audio playback to expand it into a dynamic group, and taps again to remove the device. Google's own mini-player and smart displays also offer user-driven playback routing. | Dynamic playback routing is not creation or editing of a saved named preset. It is not a documented headless operation or a guarantee that any two Cast devices can group. Google's consumer multi-room device list is not an SDK Output Switcher compatibility matrix. |
| [Home APIs Android Structure](https://developers.home.google.com/apis/android/structure#device-groups) and [iOS Structure](https://developers.home.google.com/apis/ios/structure#device-groups) | The public `GroupManagementTrait` documents `createUserDefinedGroup`, `addGroupMembers` and `removeGroupMembers` for logical, single-structure `DeviceGroup` entities. Membership is retained in Google services. Android marks Device Group APIs experimental. The [Permissions API](https://developers.home.google.com/apis/android/permissions) requires consent for the app to access a structure, with registered/verified distribution and device-type access constraints. [Android group control](https://developers.home.google.com/apis/android/device/control#control-group) says mutations require cloud connectivity. | These are real public writes, but the documentation does not map them to Google Home speaker presets, Cast group routes, or a role that permits those preset mutations. The documented Android group parts are two Matter light types; the [individual `SpeakerDevice` type](https://developers.home.google.com/apis/android/supported-device-types) is not evidence of grouped playback or preset eligibility. Do not infer interoperability from a shared name or device type. |
| [Nest Device Access](https://developers.google.com/nest/device-access/supported-devices) and [Cloud-to-cloud Speaker](https://developers.home.google.com/cloud-to-cloud/guides/speaker) | Device Access documents specific Nest device features (including Hub Max camera functions). Cloud-to-cloud describes integration of a speaker device exposed by a partner. | No documented operation to provision a Cast speaker preset or edit its members was found on either surface. |

**Hardware scope.** Google's preset support page covers Google Home/Nest
speakers and smart displays, compatible Google streaming devices and the Pixel
Tablet. It explicitly excludes Chromecast (1st gen) and requires the Pixel
Tablet to be attached to the Charging Speaker Dock to add it. Google's separate
multi-room page names Google Home Speaker, Nest Audio, Nest Mini (2nd gen), Home
Max, Home Mini, Google Home, Nest Hub (both generations), Nest Hub Max, Nest Wifi
point, Chromecast, Chromecast Ultra, Chromecast Audio, Chromecast with Google
TV, Google TV Streamer (4K) and Pixel Tablet (Hub mode only). Read its generic
Chromecast entry with the explicit first-generation preset exclusion. These are
Google's consumer support claims, not verified cassist combinations. A generic
Cast badge, a Matter speaker type or an entry in a different device program does
not establish group eligibility for a particular model, firmware or region.

**Terms boundary.** The [Cast SDK Additional Terms](https://developers.google.com/cast/docs/terms)
incorporate the [Google APIs Terms](https://developers.google.com/terms). Cast
SDK §§2.1 and 3.1–3.3 limit SDK use to the licensed interoperability scope,
protect receiver access and registration, and restrict use of the SDK or its
contents to develop a standalone equivalent. §§3.4.6 and 3.4.8 require the
SDK's playback-control APIs for playback controls and cast in response to user
requests. Google APIs Terms §2(c) limits API access to documented means; §4(a)
restricts reverse engineering/source extraction subject to applicable law.
[Google Home Developer Terms](https://developers.home.google.com/terms) §§3.2–3.4
address non-public beta confidentiality, policy compliance and unauthorized
access. These are implementation constraints, not a legal opinion or a grant
to redistribute SDK contents. The first-party UI and any reports of private
behavior supply no supported integration contract. Do not add a private endpoint,
replay first-party traffic, drive the Home app UI as a product integration or
import proprietary SDK contents into open components.

## Capability decisions

- Do not ship create, add or remove actions for saved Cast speaker presets in
  cassist (local API, Android, Home Assistant or remote control). If a surface
  needs to explain the gap, say that cassist cannot change saved Cast speaker
  groups and identify Google Home as the platform that manages them. Do not
  treat external setup as a cassist automation task or simulate success with a
  local group, a dynamic route or separate playback on the member devices.
- This is only about groups that are saved in Google Home. Cassist's
  [own speaker groups](README.md#audio-mvp) are required: several outputs on one
  bus. Always call them Cassist groups, so that nobody takes one for the other.
- Keep #18 independent. Use only documented capabilities for existing targets;
  distinguish unknown or unavailable membership from an empty roster. Do not
  double-address a group and its members or infer timing from successful
  discovery or playback. Keep all media on the engine-to-receiver path and
  local cassist operation account-free, per the [architecture](architecture.md).
- Reopen only in a separate reviewed issue with a public API contract explicitly
  covering named Cast target creation and membership writes, validated actor
  roles/scopes and revocation, platform and hardware constraints, and applicable
  terms. Before a support claim, verify permissions and denials, idempotency,
  read-back and discoverability, interruptions and recovery, and real-device
  synchronization with non-identifying evidence. Any later evaluation of Android
  dynamic routing is a separate playback capability, not a preset fallback.

**Evidence limits:** Public documentation and terms only. No Google account or
provider configuration, device test, network capture, private API, or production
change. No confirmation of model/firmware combinations, preset-specific delegated
roles, or sync behavior. This change adds no runtime work, memory or network cost.
