# Cassist on Google Play

Everything here is prepared. **Nothing was uploaded.** Uploading is a separate step, and
[the release policy](../../docs/releases.md) says when it may happen.

## The bundle

```sh
android/build-release VERSION CODE NEW-FOLDER < PACKAGE-NAME
```

It builds the release from a clean checkout, signs it, looks at the result and writes `bundle.json`: SHA-256, size,
commit, version, SDK levels, and the SHA-256 of the certificate.

- **Package name:** private. It comes on standard input. The script does not print it. The new folder holds it: in the
  bundle, the APK and `private.log`. It must be outside of every Git checkout. Never publish it, and never let a public CI job build the real app.
- **Version:** `versionName` is the CalVer of the release. `versionCode` comes from the release, and is never made up here.
- **SDK levels:** Before signing, the APK must match the app's `minSdk` and `targetSdk` and have no maximum SDK.
  Keep each setting on its own line in `app/build.gradle.kts`, as a single literal assignment such as `minSdk = 31`.
  The check reads those lines, not arbitrary Kotlin expressions.
- **Used codes:** Google Play never takes a `versionCode` twice, also not after an internal test. So
  every upload is written into [`uploads.json`](uploads.json): `versionCode`, `versionName`, `commit`, `sha256`, `track`.
- **Upload key:** an RSA key of 4096 bits, made by automation and kept in the vault of the project. `CASSIST_UPLOAD_KEYSTORE` names a
  PKCS #12 file with the entry `upload`, and `CASSIST_UPLOAD_PASSWORD` has its password. Gradle never sees them.
  Google keeps the key that signs what people install (Play App Signing). If the upload key is lost, Google can accept a new one.
- `from-bundle-unsigned.apk` is made from the bundle, for tests. Sign it with a throwaway key.

The release build has no debug access and removes unused code. The [Android app job](../../.github/workflows/android-app.yml)
builds it with a made-up name and a throwaway key.

## The listing

[`listing/en-US`](listing/en-US) has the texts and screenshots, with a caption for each. `icon.png` and `feature.png` come from
[`render`](render). [`check`](check) compares all of them with the limits of Google Play, and the privacy policy in the
app with [the public one](../../docs/privacy-policy.md).

The screenshots show the [simulated player](../simulation.md) in the release build, on an Android 16 emulator at 1080 x 1920 in
airplane mode, with Android's demo mode for the status bar. Never cut off the label of the simulation. **Before publication they are replaced
by screens of the app with a real Cassist, wherever one can show them.** The plan was
to take them on a real phone; that is still open.

## Answers for the forms

These are drafts from the source code and Google's help pages of December 2026. Compare them with the forms before use.

| Form | Answer | Reason |
| --- | --- | --- |
| Privacy policy | Address of the public page | Google also wants the text or a link in the app. It is on the page "About this app", which "New to Cassist?" and the settings open. |
| Ads | No | The app has none. |
| Sign-in details | Nothing is behind an account. Give the [instructions for the simulated player](../simulation.md#draft-play-app-access-instructions--do-not-submit-yet). | A reviewer has no player. Say openly that pairing needs one. |
| Account deletion | The app has no accounts | |
| Target audience | Decision of the owner. Proposal: 18 and over | Not made for children. A lower age brings more rules. |
| Data safety | Proposal: no data collected, none shared | See below. |

**Data safety.** Google calls it "collect" when data leaves the phone, also if it does not go to us. The app sends commands and
the choice of folders and tracks to the player of the user. Google makes an
[exception](https://support.google.com/googleplay/android-developer/answer/10787469?hl=en) for data that only the sender and the
recipient can read. That fits: the encrypted connection ends in the player itself, the app checks the key of
the player, and neither we nor a server are between them. Data is also not "shared" there if it goes out
after an action of the user, who can expect it. That fits too: the user pairs the player, and then chooses music or presses a button.
This is our reading. Google has not confirmed it. Check it again if the app ever talks to anything but the player.
