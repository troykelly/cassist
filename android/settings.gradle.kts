pluginManagement {
    repositories {
        google { content { includeGroupByRegex("com\\.android.*|com\\.google\\.testing.*|androidx.*") } }
        mavenCentral()
        // No Gradle Plugin Portal: every plugin here comes from Google.
    }
}

dependencyResolutionManagement {
    repositoriesMode = RepositoriesMode.FAIL_ON_PROJECT_REPOS
    repositories {
        google { content { includeGroupByRegex("com\\.android.*|com\\.google\\.testing.*|androidx.*") } }
        mavenCentral()
    }
}

rootProject.name = "cassist"
include(":app")
