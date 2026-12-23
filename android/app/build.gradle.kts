plugins {
    id("com.android.application") version "9.5.3"
}

android {
    namespace = "app.cassist.android"
    compileSdk = 36
    buildToolsVersion = "36.0.0"
    // The app is plain Java. Without this, the plugin adds the Kotlin library to it.
    enableKotlin = false

    defaultConfig {
        // A made-up name. The real one is private and comes with the release build.
        applicationId = "example.synthetic.cassist"
        minSdk = 31
        targetSdk = 36
        versionCode = 1
        versionName = "0.0-debug"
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
    // There is no release build until it gets its real name, version and key.
    beforeVariants(selector().withBuildType("release")) { it.enable = false }
}

tasks.withType<JavaCompile>().configureEach {
    options.compilerArgs.addAll(listOf("-Xlint:all", "-Werror"))
}

// The unit tests read these files of other components.
tasks.withType<Test>().configureEach {
    inputs.files("../../api/app-wire/local-player.examples.json", "../../custom_components/cassist/tests/upgrade_denial.json")
        .withPropertyName("sharedExamples").withPathSensitivity(PathSensitivity.NONE)
}

dependencies {
    // Tests only. The app itself has no library.
    testImplementation("junit:junit:4.13.2")
}

// The dependency report lists only modules. This also sees a library that is a local file.
tasks.register("checkNoLibrary") {
    val libraries = configurations.named("debugRuntimeClasspath").map { it.incoming.files }
    inputs.files(libraries)
    doLast {
        val names = inputs.files.map { it.name }
        check(names.isEmpty()) { "The app must have no library: $names" }
    }
}
