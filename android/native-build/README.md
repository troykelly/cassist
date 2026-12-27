# Diagnostic APK packaging probe

This is not an application or a Play artifact. It has no launcher, components,
permissions or live routes. It stages only the explicit committed diagnostic
Java units, excluding the simulation launcher, then packages a single DEX and
signs an API 36-only debug APK with a fresh ephemeral key. Unexpected source
units or compiled owners refuse; a component-free manifest alone is not enough.
It does not install or run the APK. It does not replace the first reviewed app
manifest, verified Gradle wrapper, dependency inventory or on-device testing.

## Separate Android platform compile check

`android/check-platform-adapter --commit <exact-sha> --sdk <approved-sdk>
--jdk <approved-jdk> --output <private-empty-directory>` compiles the single
`AndroidLanBinding.java` platform source and its eleven explicitly named
controller source units. It verifies the committed bytes in a clean checkout
and stages those bytes on an isolated source path. The real API 36 `android.jar`
and SDK-only `java.base` image are used with preinstalled JDK 17; the SDK-free
adapter fixture's framework doubles are never inputs. The mandatory hosted
check reuses the exact event checkout, not the diagnostic APK output or its
generated image. `bin/check` runs the SDK-free fixtures without needing tools
from the Android SDK.

The check requires the expected class families, deletes compiler scratch, and
leaves only a private `receipt.json` containing exact commit, source/tool hashes,
platform revision, SDK system-image inventory, and the compiled-class count.
No class files, manifest, DEX, APK, signer, identity stdin, permission changes,
downloads or published artifacts are involved. This proves compilation against
public SDK stubs, not on-device routing, permission behavior, or launchability.

## Separate offline simulation package check

`android/check-simulation-debug --sdk <approved-sdk> --jdk <approved-jdk>
--output <private-empty-directory>` is an explicit internal-test lane. It
refuses before inspecting SDK locations unless the three exact reviewed public
inputs are committed in a clean checkout: `SimulationActivity.java`,
`SimulatedWorkspace.java`, and their real manifest. Their fixed SHA-256
inventory is recorded in `simulation_apk.py`; update it only with independent
review of changed UI sources. The launcher lives under `app/src/simulation/java`,
outside the Gradle player’s main and player source roots. The player JVM test
rejects it on the app classpath. The two Java units are copied from checked bytes
into private scratch with an isolated source path, never compiled alongside the
live controller closure. The manifest derives from the reviewed source, adding
only fixed package `example.synthetic.cassist.simulation`, versionCode 1,
versionName `0.0-simulation`, min/target 36 and debuggable=true. No identity
argument or protected stdin is accepted. Hosted Linux CI uses the same preinstalled
SDK and JDK as the diagnostic, with separate private output. It checks the event
source bytes, receipt, launcher manifest, DEX definitions, alignment and debug
signature without uploading an APK. `bin/check` covers SDK-free cases separately.

The signed APK must contain exactly the captured single D8 output and the
permitted manifest/empty resource-table entries. Its binary manifest must
declare exactly one exported fully-qualified `SimulationActivity`, one
MAIN/LAUNCHER filter, no permissions, backup or cleartext, and the fixed
framework [`Theme.Material.NoActionBar`](https://developer.android.com/reference/android/R.style#Theme_Material_NoActionBar).
The compiled roots must be only the two reviewed public Java classes (including
their nested classes and already qualified D8 helper policy); unexpected
classes, entries, metadata, tool or source changes refuse. The existing
ephemeral v2 signature, SDK-only system image checks, and APK byte continuity
apply. `result/simulation.apk` and its separate-purpose receipt exist only
after all verification succeeds, in the operator-supplied private directory.
This is not the component-free diagnostic or a Play/release candidate. No
installation, launch, device or emulator render, upload, release, provider
access, or runtime/privacy certification is performed. The simulation path's
real SDK assembly/readback is qualified only when the exact integrated hosted
run succeeds; offline fixtures are not that evidence. A build and receipt do
not qualify runtime behavior or imply byte identity with another build.

## Preconditions

- An explicitly authorized, preprovisioned Linux x86-64 runner with platform
  `android-36`, build-tools `36.0.0`, and JDK 17 or 21. Use approved physical SDK
  and JDK directories and a clean, quiescent checkout of the exact candidate.
  The probe trusts the provisioned tools and runner, not user- or candidate-supplied
  SDKs. It performs no downloads, installation or licence acceptance.
- An empty, owner-only mode `0700` directory outside the checkout on a local
  filesystem. Do not use a public CI workspace, shared volume or a directory
  that an artifact uploader scans. The parent path and tools must remain stable
  and trusted; the advisory lock coordinates only cooperating invocations.
- The approved package supplied as one LF-terminated ASCII line on standard input from
  protected automation. Never place its value in command arguments, public CI,
  shell traces, source, logs or test fixtures. No underlying vault or key is
  read by the probe. With an unapproved/synthetic input this is only a synthetic
  test, not a verification of registration. The writer must close promptly; the
  reader refuses missing EOF, trailing bytes or input taking more than five
  seconds. Never guess a private package. CLI argument errors do not echo input.

```sh
android/check-native-debug --sdk "$APPROVED_SDK" --jdk "$APPROVED_JDK" \
  --output "$PRIVATE_OUTPUT" < "$PROTECTED_PACKAGE_INPUT"
```

The hosted check explicitly selects `--synthetic`. That mode does not read a
package from stdin and always builds for `example.synthetic.diagnostic`.
In that mode only, a failed javac invocation can report bounded counts of
fixed diagnostic categories (for example, symbol lookup, platform bootstrap,
or unclassified). These categories guide triage; they do not establish that a
particular Android API is unavailable. Two fixed runtime types used by javac
for records and string concatenation have distinct categories only when the
compiler identifies the exact type as the primary unresolved/inaccessible
symbol; diagnostic details and secondary mentions are not interpreted.
No compiler output, source/line details,
diagnostic arguments, paths or unknown diagnostic names are printed. Protected
package invocations still report a failed compiler phase only.

Java 17 syntax is compiled against Android platform classes, not the host Java
standard library. The API 36 `core-for-system-modules.jar` and `android.jar`
must both already be present. Following the [Android Gradle plugin system-image
mechanism][agp-system-image], a generated `java.base` descriptor, the core SDK
stubs, and the selected JDK's `javac`, `jmod` and `jlink` produce a temporary
system image for `javac --system`. The matching `jrt-fs.jar` only reads the
image. Before app compilation, `jimage` verifies the single module, exact
class inventory and byte equality against the SDK core archive, rejecting
implicit host JDK fallback. None of these inputs or intermediates is bundled
or published. Allow at least 512 MiB free in the private output filesystem;
this is an admission floor, not a quota. The image disables the OpenJDK
`generate-jli-classes` plug-in so that host JVM optimization classes are not
injected. Intermediates live only in the normal diagnostic scratch directory.
D8 consumes the matching platform and uses min API 36. D8
syntax transformation does not backport Java library methods; current cores
use records and library APIs such as `List.copyOf` and
`CompletableFuture.failedFuture`. Do not lower the API floor without separate
linkage and device qualification. Resource linking, DEX packaging, alignment and
v2 signing use the preinstalled tools, with no Gradle, third-party libraries or
network clients in the build workflow. The probe invokes no network tools.

An independent readback of the final APK checks the supplied package, diagnostic
version, SDK bounds, exact debug/backup policy and absence of permissions and
components. It checks the ZIP allowlist, DEX class definitions derived from the
compiled sources, alignment and signature against the fresh debug certificate.
Synthetic DEX refusals may identify a fixed category (for example, descriptor
encoding, duplicate, or a documented D8 synthetic-name shape). A shape does
not establish tool origin or allow a class through. No class names, offsets,
or descriptor bytes appear in the refusal; protected mode omits the category.
The only dashed class admitted is D8's fixed `-IA` nest-constructor marker.
Both lanes require the exact javac nest host to be a compiled input and a DEX
definition. Reciprocal `NestHost`/`NestMembers` attributes in the class files
packed for D8 establish membership. Each marker must be public, final and
synthetic, extend `Object`, and have no interfaces, annotations, fields or
methods. At least one direct constructor pair on a holder in that exact nest
must match: the original private constructor must have the same parameter
descriptor as javac emitted, and the synthetic overload must append that
exact marker type. Extra or unproven definitions still fail closed. This
check trusts provisioned D8 and does not verify constructor instructions,
call sites, toolchain authenticity or runtime behaviour.
See [R8's nest desugaring](https://r8.googlesource.com/r8/+/refs/heads/8.11/src/main/java/com/android/tools/r8/ir/desugar/nest/NestBasedAccessDesugaring.java)
and [synthetic builder](https://r8.googlesource.com/r8/+/refs/heads/8.11/src/main/java/com/android/tools/r8/synthesis/SyntheticClassBuilder.java).
The signed APK must contain exactly the
bytes captured from the single D8 output before those diagnostics run.
The minimum SDK badging field is `minSdkVersion` (Android 16 AAPT2), not the
legacy `aapt` spelling `sdkVersion`; both minimum and target must be reported
exactly once as 36 and agree with the binary manifest tree. The renderer
contract is based on [AOSP's Android 16 badging implementation][aapt2-badging].
If a resource table is present, its dump must match the recognized empty format
and exact package (when shown); unknown formats or any resource entries refuse.
The first authorized SDK run must qualify this rendering against real tool output.
This compares APK contents against the same protected input; it proves assembly
consistency, not package ownership, release authorization or device behavior.
The redacted receipt records commit, tool versions, observed hashes of the
selected tool files and SDK inputs, platform `Pkg.Revision`, the module digest,
class count, archive and image sizes, image-build time,
and APK digest and counts, not
the package. **The private APK itself contains the package and must not be shared.**
The script neither reads a prior signing key nor retains the ephemeral key in
its result; interrupted scratch may remain private and requires owner cleanup.
Normal verification failure returns nonzero without exposing tool output or a final pair.
The two files become visible together under `result/` after verification; no
power-loss durability or reproducible signing claim is made. The measurements
and hashes describe what the runner used, not a known-good SDK allowlist or
independent authenticity proof. If the hosted worktree cannot be removed, the
step fails and retains its scratch for ephemeral runner disposal. A hard
termination may prevent the normal cleanup trap from running.

[agp-system-image]: https://android.googlesource.com/platform/tools/base/+/studio-main/build-system/gradle-core/src/main/java/com/android/build/gradle/internal/dependency/JdkImageTransformDelegate.kt
[aapt2-badging]: https://android.googlesource.com/platform/frameworks/base/+/android-16.0.0_r1/tools/aapt2/dump/DumpManifest.cpp

The verifier tests use synthetic, nonexecutable fixtures and no SDK:

```sh
python3 -B -m unittest discover -s android/native-build -v
```

The future app launcher agreed with the UI work is fully qualified
`app.cassist.android.SimulationActivity`; this probe does not add that class or
register it. Its Java namespace is independent of any injected application ID.
A reviewed application obtains a separate actual manifest and on-device
qualification. Release signing, an immutable independently authorized package
binding, unified versioning, inventory readiness and publication are outside
this probe. Neither this diagnostic nor a synthetic check qualifies Play Data
Safety, Android runtime behavior or support below API 36.
