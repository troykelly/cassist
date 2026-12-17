# Development and verification

Open the repository root with Dev Containers. Use only a trusted checkout:
the baseline mounts the Docker socket. Never pass private provider settings to
build contexts, labs or CI. Use `bin/check` from the root (Git, Python 3, Bash,
Docker Compose v2.30+ with `--no-env-resolution`). CI also runs ShellCheck and
links both macOS targets. Component instructions follow the [scoped AGENTS.md
convention](https://developers.openai.com/codex/guides/agents-md); keep them
short, executable and current. No product manifests until implementation.

Allow concurrent Rust builds, Home Assistant and development services on both
hosts. Inherit the host CPU allocation; cap memory at 32 GiB, shared memory
at 2 GiB and tasks at 20,000. These are ceilings, not reservations or measured
peak requirements. Set `CASSIST_DEV_CPUS` and
`CASSIST_DEV_MEMORY` in the host shell before launch if needed. Docker Desktop
VM limits still apply. Sibling Docker jobs have separate limits; include the
Supervisor lab and Android helper when assessing total host load. On headless
x86-64 use the native toolchain, not emulation. Check KVM availability before
choosing an emulator. Use a dedicated device runner if unavailable.

Use a project-only 1Password service account for development. Never share
the developer account with CI. The `cassist-ci` GitHub environment is restricted
to `main`; only trusted jobs that actually need credentials may select it.
The scaffold workflow needs none. Never inject credentials into PR builds.

## Google Cast SDK registration

Use the `Google Cast SDK Application Cassist` item in the `Cassist` 1Password
vault. The receiver application ID is in `id`, not the Android `package name`.

- Receiver: `id`, `name`, `Receiver Application URL`
- Android sender: `package name`, `intent to join`
- Website: `website`

Read only the fields you need at the point of use. Keep field values and
credentials out of the repository, logs, PRs and CI output.

## Toolchain probe

```sh
docker build -t cassist-dev .devcontainer
docker run --rm -i --network none --tmpfs /home/vscode/.local/share/pnpm/store \
  cassist-dev bash -s -- --image < bin/check-toolchain
```

This tests the image offline without a checkout, credentials or lifecycle hooks.
The image includes uv/uvx, pnpm, Claude Code, Wrangler and a Node 26 fallback.
Its tool store is separate from the project pnpm volume. The empty mount above
checks that replacing the volume cannot hide the tools. Dev Containers features
add the managed Node installation, GitHub CLI and Docker. The agent verifies
the rebuilt container with `bin/check-toolchain --devcontainer`. Post-create
checks the baseline and configures the user environment, but no hook or manual
bootstrap is required for the tools. Image builds use `--tools-only` to skip
account, Git and shell configuration. The [tool versions](../.devcontainer/tool-versions.sh)
are install pins and minimums: keep newer working versions on PATH. Provisioning
fails if required tools cannot be installed or verified.

Use system Chromium for browser work. Add Playwright or Puppeteer as a local
test dependency only when a project needs it. This avoids global CLI conflicts
and a second browser download on every fresh container.

Linux links x86-64 and ARM64 (including Pi OS 64-bit); Darwin object
compilation is not linking. Use a Mac with Xcode Command Line Tools and the
[Apple SDK](https://doc.rust-lang.org/rustc/platform-support/apple-darwin.html)
for the final links. Add both Darwin targets with `rustup target add
aarch64-apple-darwin x86_64-apple-darwin`. Execute on target hardware before
release. Each native dependency needs matching target libraries.

## Android

JDK 21, Gradle, adb and command-line tools are available. Google distributes
Linux build-tools for x86-64. On an amd64 development machine run
`cassist-android install` for SDK 36, build-tools and platform-tools. Review the
[SDK licence](https://developer.android.com/studio) interactively. No automatic
acceptance. On ARM run these commands **on the Docker host** from the repo root
with amd64 emulation, then run the installer inside the shell:

```sh
docker build --platform linux/amd64 -f .devcontainer/Android.Dockerfile -t cassist-android .devcontainer
docker run --rm -it --platform linux/amd64 -v "$PWD/android:/project" -v cassist-sdk:/home/vscode/Android cassist-android
```

Use `cassist-android avd` once on native x86-64 Linux with KVM available to the
container (`--device /dev/kvm` and group access). Start `emulator -avd cassist
-no-window -no-audio` and check `adb devices`. Do not nest virtualisation under
emulation. On Apple Silicon use a host Android Studio ARM64 AVD or real device;
run instrumented tests from that host. Prefer real devices for discovery and
Cast. Generate the Gradle wrapper with the first Android project, then use
`./gradlew lint test connectedCheck` with the appropriate SDK and device.

## Home Assistant

`bin/ha-setup` installs isolated environments with uv; the test plugin pins an
older Core. Run `.venv-ha-core/bin/hass --version`, then `.venv-ha-core/bin/hass
-c .ha` in an isolated lab. The ignored configuration links the repository's
custom components. Run `.venv-ha-tests/bin/pytest` against future tests and
repeat installation on current stable Core; plugin coverage alone is insufficient.

The [Marketplace layout](https://contributors.home-assistant.io/marketplace/reference/repository-structure/)
requires one integration in `custom_components/cassist/`. Add root `hacs.json`,
a versioned manifest, brands and release checks with the [first functional
integration](https://contributors.home-assistant.io/marketplace/guides/integrations/).
Check distribution archive contents; do not install the monorepo as a component.

The **app** is a separate Supervisor package. Open `home-assistant/apps` alone
as a folder in Dev Containers on an isolated disposable host. This optional
[official-style lab](https://contributors.home-assistant.io/apps/guides/testing/)
requires privileged Docker-in-Docker, not privileges in the main container.
Run the **Start Home Assistant** task, then open http://localhost:7123.
Install/rebuild tasks require a real app with slug `cassist` and `config.yaml`.
Before publishing, export this subtree with its own `repository.yaml` at the
[app repository root](https://contributors.home-assistant.io/apps/guides/repository/).
Use `docker buildx build --platform linux/amd64,linux/arm64` from the future
app folder for image checks, then test Supervisor and real HA OS hardware.
Neither package is currently installable.
