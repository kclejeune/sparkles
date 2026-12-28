import org.gradle.kotlin.dsl.support.serviceOf
import org.jetbrains.kotlin.gradle.dsl.JvmDefaultMode
import org.jetbrains.kotlin.gradle.dsl.JvmTarget
import org.jetbrains.kotlin.gradle.tasks.KotlinCompile

plugins {
    `java-library`
    `maven-publish`
    signing
    alias(libs.plugins.kotlin.jvm)
    alias(libs.plugins.dokka)
}

description = "Apache Jena's DatasetGraph, transactions and query engines backed by the Sparkles engine"

// The native library and its generated Kotlin bindings are built outside Gradle (`mise run
// jvm:build`, or the Nix package). These properties name them; the defaults are where the
// mise tasks put them.
val repoRoot: File = rootDir.parentFile
val bindingsDir: Provider<String> = providers.gradleProperty("sparkles.bindings").orElse(repoRoot.resolve("target/jvm/uniffi").path)

java {
    toolchain.languageVersion = JavaLanguageVersion.of(providers.gradleProperty("sparkles.javaVersion").orElse("17").get().toInt())
    sourceCompatibility = JavaVersion.VERSION_17
    targetCompatibility = JavaVersion.VERSION_17
    withSourcesJar()
}
tasks.withType<JavaCompile>().configureEach { options.release = 17 }

// The generated bindings, with UniFFI's call helper changed to reuse its call status
// records (src/ffi/kotlin/.../UniffiCallStatusPool.kt says why). The build fails if the
// helper is not the one this expects, as after a UniFFI upgrade.
val ffiBindings = tasks.register<Sync>("ffiBindings") {
    from(bindingsDir)
    into(layout.buildDirectory.dir("generated/uniffi"))
    // Nix inputs are read-only; the copied tree must allow nested copies and patching.
    dirPermissions { unix("755") }
    filePermissions { unix("644") }
    doLast {
        val helper = listOf(
            "    var status = UniffiRustCallStatus()",
            "    val return_value = callback(status)",
            "    uniffiCheckCallStatus(errorHandler, status)",
            "    return return_value",
        ).joinToString("\n")
        val pooled = listOf(
            "    val status = UniffiCallStatusPool.acquire()",
            "    try {",
            "        val return_value = callback(status)",
            "        uniffiCheckCallStatus(errorHandler, status)",
            "        return return_value",
            "    } finally {",
            "        UniffiCallStatusPool.release(status)",
            "    }",
        ).joinToString("\n")
        val files = destinationDir.walkTopDown().filter { it.isFile && it.name.endsWith(".kt") }.toList()
        val changed = files.filter { it.readText().contains(helper) }
        check(changed.size == 1) { "expected UniFFI's call helper in one generated file, found it in ${changed.size}" }
        val file = changed.single()
        var text = file.readText().replace(helper, pooled)

        // The hand-written JNI calls (src/ffi/kotlin/.../SparklesJni.kt) borrow an object's
        // handle under its call counter, as UniFFI's own `callWithHandle` does, but without
        // the handle clone that is a native call of its own. Both `uniffiBorrowHandle` and
        // `callWithHandle` keep `this` strongly reachable via `Reference.reachabilityFence`
        // until after the native call and call-counter decrement finish, so the JVM GC /
        // `Cleaner` cannot free the native handle while it is still borrowed.
        val callWithHandle = "    internal inline fun <R> callWithHandle(block: (handle: Long) -> R): R {\n"
        val borrow = listOf(
            "    internal inline fun <R> uniffiBorrowHandle(block: (handle: Long) -> R): R {",
            "        do {",
            "            val c = this.callCounter.get()",
            "            if (c == 0L) {",
            "                throw IllegalStateException(\"\${this.javaClass.simpleName} object has already been destroyed\")",
            "            }",
            "            if (c == Long.MAX_VALUE) {",
            "                throw IllegalStateException(\"\${this.javaClass.simpleName} call counter would overflow\")",
            "            }",
            "        } while (! this.callCounter.compareAndSet(c, c + 1L))",
            "        try {",
            "            return block(this.handle)",
            "        } finally {",
            "            try {",
            "                if (this.callCounter.decrementAndGet() == 0L) {",
            "                    cleanable?.clean()",
            "                }",
            "            } finally {",
            "                java.lang.ref.Reference.reachabilityFence(this)",
            "            }",
            "        }",
            "    }",
            "",
        ).joinToString("\n", postfix = "\n")
        val objects = text.split(callWithHandle).size - 1
        check(objects >= 4) { "expected UniFFI's callWithHandle in every generated object class, found it $objects times" }
        text = text.replace(callWithHandle, borrow + callWithHandle)

        // Fence `this` across every UniFFI `callWithHandle` as well, so the wrapper stays
        // strongly reachable until after its call counter decrements.
        val callWithHandleBody = listOf(
            "        try {",
            "            return block(this.uniffiCloneHandle())",
            "        } finally {",
            "            // This decrement always matches the increment we performed above.",
            "            if (this.callCounter.decrementAndGet() == 0L) {",
            "                cleanable?.clean()",
            "            }",
            "        }",
        ).joinToString("\n")
        val fencedCallWithHandleBody = listOf(
            "        try {",
            "            return block(this.uniffiCloneHandle())",
            "        } finally {",
            "            try {",
            "                // This decrement always matches the increment we performed above.",
            "                if (this.callCounter.decrementAndGet() == 0L) {",
            "                    cleanable?.clean()",
            "                }",
            "            } finally {",
            "                java.lang.ref.Reference.reachabilityFence(this)",
            "            }",
            "        }",
        ).joinToString("\n")
        val callBodies = text.split(callWithHandleBody).size - 1
        check(callBodies == objects) { "expected $objects callWithHandle bodies in generated bindings, found $callBodies" }
        text = text.replace(callWithHandleBody, fencedCallWithHandleBody)

        // Borrow `this` under `uniffiBorrowHandle` inside `uniffiCloneHandle` too, so
        // lowering a secondary handle-owning argument (`FfiConverterType*.lower(arg)`)
        // cannot race with either explicit `close()` or GC / `Cleaner` while cloning.
        val clonePattern = Regex(
            """    fun uniffiCloneHandle\(\): Long \{\n""" +
                """        if \(handle == 0\.toLong\(\)\) \{\n""" +
                """            throw InternalException\("uniffiCloneHandle\(\) called on NoHandle object"\);\n""" +
                """        \}\n""" +
                """        return uniffiRustCall\(\) \{ status ->\n""" +
                """            UniffiLib\.(uniffi_sparkles_ffi_fn_clone_[a-z0-9_]+)\(handle, status\)\n""" +
                """        \}\n""" +
                """    \}""",
        )
        val cloneMatches = clonePattern.findAll(text).count()
        check(cloneMatches == objects) { "expected $objects uniffiCloneHandle methods in generated bindings, found $cloneMatches" }
        text = clonePattern.replace(text) { m ->
            val cloneFn = m.groupValues[1]
            listOf(
                "    fun uniffiCloneHandle(): Long {",
                "        if (handle == 0.toLong()) {",
                "            throw InternalException(\"uniffiCloneHandle() called on NoHandle object\");",
                "        }",
                "        return uniffiBorrowHandle { h ->",
                "            uniffiRustCall() { status ->",
                "                UniffiLib.$cloneFn(h, status)",
                "            }",
                "        }",
                "    }",
            ).joinToString("\n")
        }

        // Make each generated object class's `UniffiCleanAction` internal so leak-safe
        // pre-call argument lowering cleanup can free cloned handles on failure before
        // Rust receives them.
        val cleanActionDecl = "    private class UniffiCleanAction(private val handle: Long) : Runnable {"
        val cleanActions = text.split(cleanActionDecl).size - 1
        check(cleanActions == objects) { "expected $objects UniffiCleanAction classes in generated bindings, found $cleanActions" }
        text = text.replace(cleanActionDecl, "    internal class UniffiCleanAction(private val handle: Long) : Runnable {")

        // The objects that the JNI calls make are freed through JNI too, unless they are off.
        for ((ffiName, hook) in listOf("ffireadtxn" to "freeReadTxn", "ffiquery" to "freeQuery", "fficursor" to "freeCursor")) {
            val free = listOf(
                "            uniffiRustCall { status ->",
                "                UniffiLib.uniffi_sparkles_ffi_fn_free_$ffiName(handle, status)",
                "            }",
            ).joinToString("\n")
            check(text.split(free).size == 2) { "expected one clean action for $ffiName in the generated bindings" }
            text = text.replace(free, "            if (!SparklesJni.$hook(handle)) " + free.trimStart())
        }

        // Guard every generated UniFFI call site so that if lowering any argument (for
        // example, a closed secondary `FfiOperation` / `FfiReadTxn` / `FfiBackupRepository`
        // throwing `IllegalStateException` in `uniffiCloneHandle()`) or acquiring the call
        // status fails before invoking `UniffiLib.*`, every already-cloned handle (including
        // the receiver handle from `callWithHandle`) and every already-lowered `RustBuffer`
        // or callback handle is freed instead of leaked. Once `_uniffiConsumed = true`
        // immediately before the native call, Rust owns all lowered arguments and frees them
        // even when returning an error or panic.
        val objectConverters: Map<String, String> = Regex(
            """public object (FfiConverterType([A-Za-z0-9_]+))\s*:\s*FfiConverter<\2,\s*Long>""",
        ).findAll(text).associate { it.groupValues[1] to it.groupValues[2] }
        check(objectConverters.size == objects) {
            "expected $objects object FfiConverters in generated bindings, found ${objectConverters.size}"
        }
        val rustBufferConverters: Set<String> = buildSet {
            add("FfiConverterString")
            Regex("""public object (FfiConverter[A-Za-z0-9_]+)\s*:\s*FfiConverterRustBuffer<""")
                .findAll(text).forEach { add(it.groupValues[1]) }
        }
        val callbackConverters: Set<String> = Regex(
            """public object (FfiConverter[A-Za-z0-9_]+)\s*:\s*FfiConverterCallbackInterface<""",
        ).findAll(text).map { it.groupValues[1] }.toSet()
        val primitiveConverters: Set<String> = Regex(
            """public object (FfiConverter[A-Za-z0-9_]+)\s*:\s*FfiConverter<[^,>]+,\s*(?:Byte|Short|Int|Long|Float|Double)>""",
        ).findAll(text).map { it.groupValues[1] }.filterTo(mutableSetOf()) { it !in objectConverters }

        fun rewriteCall(
            hasReceiver: Boolean,
            rustCallExpr: String,
            nativeFn: String,
            rawArgs: String,
        ): String {
            val parts = rawArgs.split(',').map { it.trim() }.filter { it.isNotEmpty() }
            val argExprs = if (hasReceiver) {
                check(parts.firstOrNull() == "it") { "expected receiver `it` as first argument of $nativeFn, got $parts" }
                parts.drop(1)
            } else {
                parts
            }
            val decls = mutableListOf<String>()
            val lowers = mutableListOf<String>()
            val passArgs = mutableListOf<String>()
            val cleanups = mutableListOf<String>()
            if (hasReceiver) {
                passArgs.add("it")
                cleanups.add("try { UniffiCleanAction(it).run() } catch (_sup: Throwable) { _t.addSuppressed(_sup) }")
            }
            argExprs.forEachIndexed { idx, expr ->
                val convMatch = Regex("""^(FfiConverter[A-Za-z0-9_]+)\.lower\((.+)\)$""").matchEntire(expr)
                    ?: error("unexpected generated argument expression in $nativeFn: $expr")
                val conv = convMatch.groupValues[1]
                val vName = "_uniffiV$idx"
                val slotName = "_uniffiArg$idx"
                passArgs.add(vName)
                when {
                    conv in objectConverters -> {
                        val cls = objectConverters.getValue(conv)
                        decls.add("var $slotName: Long = 0L")
                        lowers.add("val $vName = $expr")
                        lowers.add("$slotName = $vName")
                        cleanups.add("try { if ($slotName != 0L) $cls.UniffiCleanAction($slotName).run() } catch (_sup: Throwable) { _t.addSuppressed(_sup) }")
                    }
                    conv in rustBufferConverters -> {
                        decls.add("var $slotName: RustBuffer.ByValue? = null")
                        lowers.add("val $vName = $expr")
                        lowers.add("$slotName = $vName")
                        cleanups.add("try { $slotName?.let { RustBuffer.free(it) } } catch (_sup: Throwable) { _t.addSuppressed(_sup) }")
                    }
                    conv in callbackConverters -> {
                        decls.add("var $slotName: Long = 0L")
                        lowers.add("val $vName = $expr")
                        lowers.add("$slotName = $vName")
                        cleanups.add("try { if ($slotName != 0L) $conv.handleMap.remove($slotName) } catch (_sup: Throwable) { _t.addSuppressed(_sup) }")
                    }
                    conv in primitiveConverters -> {
                        lowers.add("val $vName = $expr")
                    }
                    else -> error("unrecognized FfiConverter in generated call $nativeFn: $conv")
                }
            }
            // Nothing owns a native resource before the call; keep the original call untouched.
            if (cleanups.isEmpty()) {
                val argList = if (argExprs.isEmpty()) "_status" else argExprs.joinToString(", ") + ", _status"
                return "    $rustCallExpr { _status ->\n    UniffiLib.$nativeFn($argList)\n}"
            }
            val nativeCallArgs = (passArgs + "_status").joinToString(", ")
            val sb = StringBuilder()
            if (hasReceiver) {
                sb.append("    callWithHandle {\n")
            } else {
                sb.append("    run {\n")
            }
            sb.append("        var _uniffiConsumed = false\n")
            for (d in decls) sb.append("        ").append(d).append('\n')
            sb.append("        try {\n")
            for (l in lowers) sb.append("            ").append(l).append('\n')
            sb.append("            ").append(rustCallExpr).append(" { _status ->\n")
            sb.append("                _uniffiConsumed = true\n")
            sb.append("                UniffiLib.").append(nativeFn).append('(').append(nativeCallArgs).append(")\n")
            sb.append("            }\n")
            sb.append("        } catch (_t: Throwable) {\n")
            sb.append("            if (!_uniffiConsumed) {\n")
            for (c in cleanups.asReversed()) sb.append("                ").append(c).append('\n')
            sb.append("            }\n")
            sb.append("            throw _t\n")
            sb.append("        }\n")
            sb.append("    }")
            return sb.toString()
        }

        val methodCallRegex = Regex(
            """    callWithHandle \{\n    (uniffiRustCall(?:WithError\(FfiException\)|\(\))) \{ _status ->\n    UniffiLib\.(uniffi_sparkles_ffi_fn_method_[a-z0-9_]+)\((.*?),\s*_status\)\n\}\n    \}""",
            setOf(RegexOption.DOT_MATCHES_ALL),
        )
        val totalMethodCalls = text.split("    callWithHandle {").size - 1
        var matchedMethodCalls = 0
        text = methodCallRegex.replace(text) { m ->
            matchedMethodCalls++
            rewriteCall(true, m.groupValues[1], m.groupValues[2], m.groupValues[3])
        }
        check(matchedMethodCalls == totalMethodCalls) {
            "expected all $totalMethodCalls callWithHandle method calls to match lowering guard pattern, matched $matchedMethodCalls"
        }

        val nonMethodCallRegex = Regex(
            """    (uniffiRustCall(?:WithError\(FfiException\)|\(\))) \{ _status ->\n    UniffiLib\.(uniffi_sparkles_ffi_fn_(?:func|constructor)_[a-z0-9_]+)\((.*?)\s*_status\)\n\}""",
            setOf(RegexOption.DOT_MATCHES_ALL),
        )
        var matchedNonMethodCalls = 0
        text = nonMethodCallRegex.replace(text) { m ->
            matchedNonMethodCalls++
            rewriteCall(false, m.groupValues[1], m.groupValues[2], m.groupValues[3])
        }
        check(matchedNonMethodCalls >= 10) {
            "expected top-level/constructor UniFFI calls to match lowering guard pattern, matched $matchedNonMethodCalls"
        }
        file.writeText(text)
    }
}

// The generated bindings compile on their own: they are public Kotlin that explicit API mode
// would reject, and their warnings are not ours. Their classes go into this jar.
val ffi: SourceSet = sourceSets.create("ffi") {
    kotlin.srcDir(ffiBindings)
}

kotlin {
    jvmToolchain(providers.gradleProperty("sparkles.javaVersion").orElse("17").get().toInt())
    explicitApi()
    compilerOptions {
        jvmTarget = JvmTarget.JVM_17
        jvmDefault = JvmDefaultMode.NO_COMPATIBILITY
        // deprecations of Jena 5.6 are removals in Jena 6
        allWarningsAsErrors = true
    }
}

tasks.named<KotlinCompile>("compileTestKotlin") {
    compilerOptions.allWarningsAsErrors = false
}
if (providers.gradleProperty("sparkles.jenaVersion").orNull?.startsWith("6.") == true) {
    // Jena 6 moved jena-core's JUnit 3 Graph and Model suites to other packages and dropped
    // their shared fixtures. The ARQ suites and our round-trip tests still run on this line.
    kotlin.sourceSets.named("test") {
        kotlin.exclude("**/contract/TestGraphSparkles.kt", "**/contract/TestModelSparkles.kt")
    }
}

tasks.named<KotlinCompile>("compileFfiKotlin") {
    compilerOptions {
        allWarningsAsErrors = false
        suppressWarnings = true
    }
}

// The HTTP client checks of `mise run test:jena-clients`, which JenaClientsTest runs
// against Jena's Fuseki over a Sparkles dataset.
sourceSets.test { java.srcDir(repoRoot.resolve("testsuite/jena-clients")) }

// jena-core's Model suite loads documents by the URL of its resources, and RIOT opens none
// that is inside a JAR, so they are unpacked ahead of the JAR on the test classpath.
val jenaTestData = tasks.register<Sync>("jenaTestData") {
    val archives = serviceOf<ArchiveOperations>()
    val coreTests = Regex("jena-core-.*-tests\\.jar")
    from(configurations.testRuntimeClasspath.flatMap { it.elements }.map { jars ->
        jars.filter { coreTests.matches(it.asFile.name) }.map { archives.zipTree(it) }
    })
    include("modelReading/**", "ontology/**", "wg/**")
    into(layout.buildDirectory.dir("jena-test-data"))
}
sourceSets.test { resources.srcDir(jenaTestData) }

dependencies {
    "ffiImplementation"(libs.jna)
    api(libs.jena.arq)
    api(files(ffi.output.classesDirs).builtBy(tasks.named("compileFfiKotlin")))
    runtimeOnly(project(":sparkles-jena-natives"))
    implementation(libs.jna)
    implementation(libs.jspecify)
    implementation(libs.slf4j.api)
    // the TDB2 import; checked for at the call
    compileOnly(libs.jena.tdb2)
    // SparklesOnt.model builds a jena-ontapi model; programs that call it add the module
    compileOnly(libs.jena.ontapi)

    testImplementation(platform(libs.junit.bom))
    testImplementation(libs.junit.jupiter)
    testRuntimeOnly(libs.junit.platform.launcher)
    testImplementation(libs.junit4)
    testRuntimeOnly(libs.junit.vintage)
    testImplementation(variantOf(libs.jena.arq) { classifier("tests") })
    testImplementation(variantOf(libs.jena.core) { classifier("tests") })
    testImplementation(variantOf(libs.jena.base) { classifier("tests") })
    testImplementation(libs.jena.tdb2)
    testImplementation(libs.jena.ontapi)
    testImplementation(libs.jena.rdfconnection)
    testImplementation(libs.jena.fuseki.main)
    testRuntimeOnly(libs.slf4j.simple)
}

tasks.processResources {
    val v = project.version.toString()
    inputs.property("version", v)
    filesMatching("**/sparkles-jena.properties") {
        expand("version" to v)
    }
}

tasks.jar {
    from(ffi.output)
    // the project's license, and the notices of the crates the native library links
    from(repoRoot.resolve("LICENSE")) { into("META-INF") }
    from(layout.projectDirectory.file("THIRD_PARTY_LICENSES.md")) { into("META-INF") }
    manifest {
        attributes(
            "Implementation-Title" to "sparkles-jena",
            "Automatic-Module-Name" to "io.github.kclejeune.sparkles.jena",
            "Implementation-Version" to project.version,
            "Enable-Native-Access" to "ALL-UNNAMED",
        )
    }
}

tasks.named<Jar>("sourcesJar") {
    from(ffi.allSource)
    // the native library is a resource, not a source
    exclude("io/github/kclejeune/sparkles/native/**")
}

tasks.withType<Test>().configureEach {
    useJUnitPlatform()
    maxHeapSize = "2g"
    jvmArgs("-XX:+EnableDynamicAgentLoading")
    systemProperty("org.slf4j.simpleLogger.defaultLogLevel", "warn")
    testLogging {
        events("failed", "skipped")
        exceptionFormat = org.gradle.api.tasks.testing.logging.TestExceptionFormat.FULL
        showStandardStreams = false
    }
}

// The JVM checks the JNI calls that the native library makes in this run. It also reports
// JNA on nearly every UniFFI call, over 1 GB in all, so its output goes to a file. JniCheckLog
// (in the test sources) reads the file, and the task fails on a report that is not JNA's.
val jniLog = tasks.test.get().temporaryDir.resolve("vm.log")
val jniReport = tasks.test.get().temporaryDir.resolve("jni-check.txt")
val jniCheckMain = "io.github.kclejeune.sparkles.jena.JniCheckLogKt"

// Removes the log however the tests end. After a failure an excerpt of it stays in
// jni-check.txt: the reports that are not JNA's and the last lines.
val jniCheckCleanup = tasks.register("jniCheckCleanup") {
    val (log, report, checker) = Triple(jniLog, jniReport, jniCheckMain)
    val checkerClasspath: FileCollection = sourceSets.test.get().runtimeClasspath
    val processes = serviceOf<ExecOperations>()
    doLast {
        try {
            // the check of a passing run deletes a log without findings
            if (log.exists() && !report.exists()) {
                processes.javaexec {
                    classpath(checkerClasspath)
                    mainClass = checker
                    args(log, report, "--tail")
                    isIgnoreExitValue = true
                }
            }
        } finally {
            log.delete()
        }
        if (report.exists()) logger.error("An excerpt of the JVM's output is in $report")
    }
}
tasks.test {
    val (log, report, checker) = Triple(jniLog, jniReport, jniCheckMain)
    val checkerClasspath: FileCollection = sourceSets.test.get().runtimeClasspath
    val processes = serviceOf<ExecOperations>()
    jvmArgs(
        "-Xcheck:jni",
        "-XX:+UnlockDiagnosticVMOptions",
        "-XX:-DisplayVMOutput",
        "-XX:+LogVMOutput",
        "-XX:LogFile=${log.relativeTo(projectDir)}",
    )
    finalizedBy(jniCheckCleanup)
    doFirst {
        log.delete()
        report.delete()
    }
    doLast {
        processes.javaexec {
            classpath(checkerClasspath)
            mainClass = checker
            args(log, report)
        }
        log.delete()
    }
}

// The suite again with the hand-written JNI calls off (SparklesJni), so that both paths
// of every call they cover give the same answers and errors.
val testUniffi = tasks.register<Test>("testUniffi") {
    description = "Runs the tests with -Dsparkles.jni=false, on UniFFI's calls alone"
    group = "verification"
    testClassesDirs = sourceSets.test.get().output.classesDirs
    classpath = sourceSets.test.get().runtimeClasspath
    systemProperty("sparkles.jni", "false")
    shouldRunAfter(tasks.test)
}
tasks.check { dependsOn(testUniffi) }

// The performance check of P04 §5.4, not part of `check`:
// ./gradlew :sparkles-jena:perfCheck -Pdata=DATA.nt -Pqueries=QUERIES.tsv [-Piterations=10] [-Ptdb2=false]
tasks.register<JavaExec>("perfCheck") {
    description = "Times queries through Jena on Sparkles, through the native library alone, and on TDB2"
    classpath = sourceSets.test.get().runtimeClasspath
    mainClass = "io.github.kclejeune.sparkles.jena.PerfCheck"
    maxHeapSize = "8g"
    jvmArgs("-Dorg.slf4j.simpleLogger.defaultLogLevel=warn", "-Xss64m")
    args(
        providers.gradleProperty("data").orElse("data.nt").get(),
        providers.gradleProperty("queries").orElse("queries.tsv").get(),
        providers.gradleProperty("iterations").orElse("10").get(),
        if (providers.gradleProperty("tdb2").orElse("true").get() == "false") "notdb" else "tdb",
    )
}

// The binding comparison of scripts/bench-bindings/bench.py runs
// io.github.kclejeune.sparkles.jena.bench.BindingsBench (a test class, so not shipped) in
// plain JVMs. `bindingsBenchClasspath` writes the classpaths it uses: the test runtime
// classpath, and the same with a copy of the generated bindings that counts native calls
// placed first. The counting copy increments a counter in UniFFI's call helper, which every
// generated call goes through, and in each hand-written JNI call of SparklesJni, and
// compiles with the module name of the `ffi` source set.
val countingBindingsDir = layout.buildDirectory.dir("bindings-bench/counting-src")
val callCountingBindings = tasks.register<Sync>("callCountingBindings") {
    from(ffiBindings)
    from("src/ffi/kotlin")
    into(countingBindingsDir)
    val marker = "    val status = UniffiCallStatusPool.acquire()"
    val jniMarker = "// counted native call"
    filter { line ->
        when {
            line == marker -> "    UniffiCallCounter.calls.increment()\n$line"
            line.trim() == jniMarker ->
                line.replace(jniMarker, "UniffiCallCounter.calls.increment(); UniffiCallCounter.jniCalls.increment()")
            else -> line
        }
    }
}
val benchCalls: SourceSet = sourceSets.create("benchCalls") {
    kotlin.srcDir(callCountingBindings)
    compileClasspath = ffi.compileClasspath
}
tasks.named<KotlinCompile>("compileBenchCallsKotlin") {
    compilerOptions {
        moduleName.set("sparkles-jena_ffi")
        allWarningsAsErrors = false
        suppressWarnings = true
    }
}
tasks.register("bindingsBenchClasspath") {
    description = "Compiles the binding comparison and writes its classpaths to build/bindings-bench"
    val runtime = sourceSets.test.get().runtimeClasspath
    val counting: FileCollection = files(benchCalls.output)
    dependsOn(runtime, counting)
    val dir = layout.buildDirectory.dir("bindings-bench")
    outputs.dir(dir)
    doLast {
        val d = dir.get().asFile
        d.resolve("classpath.txt").writeText(runtime.files.joinToString(File.pathSeparator) + "\n")
        d.resolve("classpath-calls.txt").writeText((counting.files + runtime.files).joinToString(File.pathSeparator) + "\n")
    }
}

publishing { publications { create<MavenPublication>("maven") { from(components["java"]) } } }

configurations.configureEach { resolutionStrategy.eachDependency { if (requested.group == "org.apache.jena" && providers.gradleProperty("sparkles.jenaVersion").isPresent) useVersion(providers.gradleProperty("sparkles.jenaVersion").get()) } }

// HTML documentation is also carried as the standard Maven documentation artifact.
dokka {
    dokkaPublications.html { outputDirectory.set(layout.buildDirectory.dir("dokka/html")) }
    dokkaSourceSets.configureEach {
        if (name != "main") suppress.set(true)
        perPackageOption { matchingRegex.set(".*\\.internal.*"); suppress.set(true) }
        enableJdkDocumentationLink.set(false)
        enableKotlinStdLibDocumentationLink.set(false)
    }
}
val documentationJar = tasks.register<Jar>("documentationJar") {
    dependsOn(tasks.named("dokkaGeneratePublicationHtml"))
    archiveClassifier.set("javadoc")
    from(layout.buildDirectory.dir("dokka/html"))
}
tasks.assemble { dependsOn(documentationJar) }
publishing.publications.named<MavenPublication>("maven") { artifact(documentationJar) }
