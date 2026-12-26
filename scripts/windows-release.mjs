import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdirSync, readFileSync, readdirSync, renameSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";

const action = process.argv[2];
// The drive letter follows the shell, so d: and D: have to compare equal.
const target = resolve(process.env.CARGO_TARGET_DIR || "target").replace(/^[a-z]:/, drive => drive.toUpperCase());
const release = join(target, "release");
const record = "target/windows-release.json";
const injector = "equicord-inject.exe";
const files = ["equicord.dll", injector, "equicord.pdb", "equicord_inject.pdb"];

function run(command, args) {
    const result = spawnSync(command, args, { stdio: "inherit" });
    if (result.error) throw result.error;
    if (result.status !== 0) process.exit(result.status ?? 1);
}

function compile() {
    const result = spawnSync("cargo", [
        "build", "--release", "--workspace", "--locked", "--target-dir", target,
        "--message-format=json-render-diagnostics",
    ], { encoding: "utf8", stdio: ["inherit", "pipe", "inherit"], maxBuffer: 32 * 1024 * 1024 });
    if (result.error) throw result.error;
    if (result.status !== 0) process.exit(result.status ?? 1);
    // A configured target triple can redirect Cargo while an old host build still exists.
    const outputs = new Set();
    for (const line of result.stdout.split("\n")) {
        if (!line.trim()) continue;
        const event = JSON.parse(line);
        if (event.reason !== "compiler-artifact") continue;
        for (const file of event.filenames) outputs.add(resolve(file));
    }
    for (const file of files) {
        if (!outputs.has(join(release, file))) throw new Error(`Cargo did not report ${join(release, file)}`);
    }
}

function hash(file) {
    return createHash("sha256").update(readFileSync(file)).digest("hex");
}

function inputs() {
    const digest = createHash("sha256");
    function add(path) {
        digest.update(path).update("\0").update(hash(path));
    }
    function walk(dir) {
        for (const entry of readdirSync(dir, { withFileTypes: true }).sort((a, b) => a.name.localeCompare(b.name))) {
            const path = join(dir, entry.name);
            if (entry.isFile()) add(path);
            else if (entry.isDirectory() && !["node_modules", "target"].includes(entry.name)) walk(path);
        }
    }
    for (const file of ["Cargo.lock", "Cargo.toml", "rust-toolchain.toml"]) add(file);
    for (const dir of ["crates", "plugins", "dist/plugins", "dist/quick-css"]) walk(dir);
    return digest.digest("hex");
}

function snapshot(source) {
    const hashes = Object.fromEntries(files.map(name => [name, hash(join(release, name))]));
    return { release, source, hashes };
}

if (action === "build") {
    const source = inputs();
    compile();
    if (source !== inputs()) throw new Error("Sources changed during compilation. Run just build again.");
    mkdirSync("target", { recursive: true });
    const temp = `${record}.${process.pid}.tmp`;
    writeFileSync(temp, JSON.stringify(snapshot(source), null, 2) + "\n", { flag: "wx" });
    renameSync(temp, record);
}

let expected;
try {
    expected = JSON.parse(readFileSync(record, "utf8"));
} catch (cause) {
    throw new Error("Missing or unreadable Windows Release record. Run just build.", { cause });
}
if (expected.release !== release) {
    throw new Error(`The last build used ${expected.release}. Check CARGO_TARGET_DIR or run just build.`);
}
const actual = snapshot(action === "uninstall" ? expected.source : inputs());
if (JSON.stringify(expected) !== JSON.stringify(actual)) {
    throw new Error("The Release directory, inputs or outputs differ from the last build. Run just build.");
}
console.log("Verified", release, actual.hashes);
switch (action) {
    case "build":
    case "verify":
        break;
    case "launch":
        run(join(release, injector), []);
        break;
    case "install":
    case "uninstall":
        run(join(release, injector), [`--${action}`]);
        break;
    default:
        throw new Error("Unknown release action.");
}
