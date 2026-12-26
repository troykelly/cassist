plugins {
    id("com.android.application") version "9.5.3"
}

// The real name is private, and the version belongs to the release. Only android/build-release gives them.
val releaseName = providers.environmentVariable("CASSIST_ANDROID_PACKAGE")
val releaseVersion = providers.environmentVariable("CASSIST_ANDROID_VERSION_NAME")
val releaseCode = providers.environmentVariable("CASSIST_ANDROID_VERSION_CODE")

android {
    namespace = "app.cassist.android"
    compileSdk = 36
    buildToolsVersion = "36.0.0"
    // The app is plain Java. Without this, the plugin adds the Kotlin library to it.
    enableKotlin = false

    defaultConfig {
        // A made-up name, for every build but the release.
        applicationId = "example.synthetic.cassist"
        minSdk = 31
        targetSdk = 36
        versionCode = 1
        versionName = "0.0-debug"
    }

    buildTypes {
        // Not signed here: Gradle never sees the key.
        release {
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"))
            // android/build-release records the commit. These two would add data that nobody here can read.
            vcsInfo.include = false
        }
    }
    dependenciesInfo {
        includeInApk = false
        includeInBundle = false
    }

    // A packaging probe compiles every file of src/main/java without Android resources,
    // and src/main/AndroidManifest.xml is reserved for the simulation probe.
    sourceSets.named("main") {
        manifest.srcFile("src/player/AndroidManifest.xml")
        java.directories.add("src/player/java")
        res.directories.clear()
        res.directories.add("src/player/res")
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    lint {
        warningsAsErrors = true
        // These ask for newer versions than the pinned ones. They change from day
        // to day, so they would fail a build that nobody touched.
        disable += listOf("AndroidGradlePluginVersion", "GradleDependency", "NewerVersionAvailable", "OldTargetApi")
    }
}

androidComponents {
    // Without its name and version there is no release build.
    beforeVariants(selector().withBuildType("release")) { it.enable = releaseName.isPresent }
    onVariants(selector().withBuildType("release")) { variant ->
        variant.applicationId.set(releaseName)
        variant.outputs.forEach {
            it.versionName.set(releaseVersion)
            it.versionCode.set(releaseCode.map(String::toInt))
        }
    }
}

tasks.withType<JavaCompile>().configureEach {
    options.compilerArgs.addAll(listOf("-Xlint:all", "-Werror"))
}

// The unit tests read these files of other components.
tasks.withType<Test>().configureEach {
    inputs.files("../../api/app-wire/local-player.examples.json", "../../api/router/examples.json", "../../api/discovery/announcements.json", "../../api/app-wire/found-address.examples.json", "../../api/app-wire/follow-address.examples.json", "../../custom_components/cassist/tests/upgrade_denial.json")
        .withPropertyName("sharedExamples").withPathSensitivity(PathSensitivity.NONE)
}

dependencies {
    // Reads the pairing code in a picture. The app has no other library. Its notices are in values/privacy.xml.
    implementation("com.google.zxing:core:3.6.0")
    // Tests only.
    testImplementation("junit:junit:4.13.2")
}

// The dependency report lists only modules. This also sees a library that is a local file.
tasks.register("checkLibraries") {
    val build = if (releaseName.isPresent) "release" else "debug"
    val libraries = configurations.named("${build}RuntimeClasspath").map { it.incoming.files }
    inputs.files(libraries)
    doLast {
        val names = inputs.files.map { it.name }
        check(names == listOf("core-3.6.0.jar")) { "The app may have ZXing core 3.6.0 and no other library: $names" }
    }
}
