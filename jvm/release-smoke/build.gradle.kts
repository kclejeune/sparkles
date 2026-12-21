plugins { application }

repositories {
    // Resolve only the verified files for this release, even when Central also has a copy.
    exclusiveContent {
        forRepository {
            maven { url = uri(providers.gradleProperty("verifiedRepo").get()) }
        }
        filter { includeGroup("io.github.kclejeune") }
    }
    mavenCentral()
}

val smokeVersion = providers.gradleProperty("smokeVersion").get()
dependencies {
    implementation("io.github.kclejeune:sparkles-jena-all:$smokeVersion")
    implementation("org.apache.jena:jena-arq:5.6.0")
}

application { mainClass.set("Smoke") }
