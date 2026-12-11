import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { access, copyFile, mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

const repoRoot = fileURLToPath(new URL("..", import.meta.url));
const devIcnsPath = join(repoRoot, "crates/socode-gpui/icons/socode-dev.icns");
const prodIcnsPath = join(repoRoot, "crates/socode-gpui/icons/icon.icns");
const prodAssetsCarPath = join(repoRoot, "crates/socode-gpui/macos/Assets.car");
const helperVariants = ["", " (GPU)", " (Renderer)", " (Plugin)", " (Alerts)"];

const isMac = process.platform === "darwin";

async function exists(path) {
  try {
    await access(path);
    return true;
  } catch {
    return false;
  }
}

async function setupTarget(t, profile) {
  const root = await mkdtemp(join(tmpdir(), "socode-bundle-test-"));
  t.after(() => rm(root, { recursive: true, force: true }));
  const targetRoot = join(root, "target");
  const profileDir = join(targetRoot, profile);
  const cefDir = join(root, "cef/Chromium Embedded Framework.framework");
  await mkdir(profileDir, { recursive: true });
  await mkdir(join(cefDir, "Libraries"), { recursive: true });
  // Use a signed macOS Mach-O stub so lipo and codesign exercise the real bundle flow.
  for (const bin of ["socode-gpui", "socode-cef-helper", "socode-pty-exec"]) {
    await copyFile("/usr/bin/true", join(profileDir, bin));
  }
  await copyFile("/usr/bin/true", join(cefDir, "Chromium Embedded Framework"));
  await copyFile("/usr/bin/true", join(cefDir, "Libraries/libmock.dylib"));
  return { root, targetRoot, profileDir, cefDir };
}

function runCommand(cmd, args, options = {}) {
  const result = spawnSync(cmd, args, {
    cwd: repoRoot,
    encoding: "utf8",
    ...options,
  });
  assert.equal(result.error, undefined, result.error?.message);
  const output = (result.stdout ?? "") + (result.stderr ?? "");
  assert.equal(result.status, 0, `${cmd} ${args.join(" ")} failed:\n${output}`);
  return output;
}

function bundle(profile, targetRoot, cefDir, { appName, dataMode, extraEnv = {} }) {
  const args = ["scripts/bundle-macos.sh", profile, targetRoot, ""];
  if (dataMode) {
    args.push(dataMode);
  }
  return runCommand("bash", args, {
    env: {
      ...process.env,
      SOCODE_APP_NAME: appName,
      SOCODE_SIGNING_IDENTITY: "-",
      SOCODE_UPDATER: "0",
      SOCODE_CEF_FRAMEWORK: cefDir,
      ...extraEnv,
    },
  });
}

test(
  "development profile packages the dev icon regardless of app name or data mode",
  { skip: !isMac },
  async (t) => {
    const { targetRoot, profileDir, cefDir } = await setupTarget(t, "native-dev");
    const appName = "SOCode Custom";
    bundle("native-dev", targetRoot, cefDir, { appName, dataMode: "installed-data" });

    const app = join(profileDir, `${appName}.app`);
    const resources = join(app, "Contents/Resources");
    assert.equal(await exists(join(app, "Icon\r")), true);
    assert.equal(await exists(join(resources, "socode-dev.icns")), true);
    assert.equal(await exists(join(resources, "socode.icns")), false);
    assert.equal(await exists(join(resources, "Assets.car")), false);
    assert.deepEqual(
      await readFile(join(resources, "socode-dev.icns")),
      await readFile(devIcnsPath),
    );

    const plistPath = join(app, "Contents/Info.plist");
    runCommand("plutil", ["-lint", plistPath]);
    const plist = await readFile(plistPath, "utf8");
    assert.match(plist, /<key>CFBundleIconFile<\/key><string>socode-dev\.icns<\/string>/);
    assert.match(plist, /<key>SOCodeDevelopmentBuild<\/key><true\/>/);
    assert.match(plist, /<key>SOCodeDataMode<\/key><string>installed-data<\/string>/);
    assert.doesNotMatch(plist, /<key>CFBundleIconName<\/key>/);

    const expectedDevIcns = await readFile(devIcnsPath);
    for (const variant of helperVariants) {
      const helperApp = join(app, "Contents/Frameworks", `${appName} Helper${variant}.app`);
      const helperRes = join(helperApp, "Contents/Resources");
      assert.equal(await exists(join(helperApp, "Icon\r")), false);
      assert.equal(await exists(join(helperRes, "socode-dev.icns")), true);
      assert.equal(await exists(join(helperRes, "socode.icns")), false);
      assert.deepEqual(await readFile(join(helperRes, "socode-dev.icns")), expectedDevIcns);
      const helperPlist = await readFile(join(helperApp, "Contents/Info.plist"), "utf8");
      assert.match(helperPlist, /<key>CFBundleIconFile<\/key><string>socode-dev\.icns<\/string>/);
    }

    runCommand("codesign", ["--verify", app]);
    const strict = spawnSync("codesign", ["--verify", "--deep", "--strict", app], {
      cwd: repoRoot,
      encoding: "utf8",
    });
    assert.notEqual(strict.status, 0);
    assert.match(
      (strict.stdout ?? "") + (strict.stderr ?? ""),
      /resource fork, Finder information, or similar detritus not allowed/,
    );
  },
);

test(
  "repeated development packaging cleans stale resources and reapplies the custom icon",
  { skip: !isMac },
  async (t) => {
    const { targetRoot, profileDir, cefDir } = await setupTarget(t, "native-dev");
    const appName = "SOCode Dev";
    const app = join(profileDir, `${appName}.app`);
    const resources = join(app, "Contents/Resources");
    await mkdir(resources, { recursive: true });
    await writeFile(join(resources, "socode.icns"), "stale-prod-icns");
    await writeFile(join(resources, "Assets.car"), "stale-prod-assets");

    for (let run = 0; run < 3; run += 1) {
      bundle("native-dev", targetRoot, cefDir, { appName, dataMode: "dev-data" });
      assert.equal(await exists(join(app, "Icon\r")), true);
      assert.equal(await exists(join(resources, "socode-dev.icns")), true);
      assert.equal(await exists(join(resources, "socode.icns")), false);
      assert.equal(await exists(join(resources, "Assets.car")), false);
      runCommand("codesign", ["--verify", app]);
    }
  },
);

test(
  "release profile keeps production icons and Assets.car without leaking dev assets",
  { skip: !isMac },
  async (t) => {
    const { targetRoot, profileDir, cefDir } = await setupTarget(t, "release");
    const appName = "SOCode";
    const app = join(profileDir, `${appName}.app`);
    const resources = join(app, "Contents/Resources");
    await mkdir(resources, { recursive: true });
    await writeFile(join(resources, "socode-dev.icns"), "stale-dev-icns");
    await writeFile(join(app, "Icon\r"), "");

    bundle("release", targetRoot, cefDir, { appName, dataMode: "installed-data" });

    assert.equal(await exists(join(app, "Icon\r")), false);
    assert.equal(await exists(join(resources, "socode.icns")), true);
    assert.equal(await exists(join(resources, "Assets.car")), true);
    assert.equal(await exists(join(resources, "socode-dev.icns")), false);
    assert.deepEqual(await readFile(join(resources, "socode.icns")), await readFile(prodIcnsPath));
    assert.deepEqual(
      await readFile(join(resources, "Assets.car")),
      await readFile(prodAssetsCarPath),
    );

    const plistPath = join(app, "Contents/Info.plist");
    runCommand("plutil", ["-lint", plistPath]);
    const plist = await readFile(plistPath, "utf8");
    assert.match(plist, /<key>CFBundleIconFile<\/key><string>socode\.icns<\/string>/);
    assert.match(plist, /<key>CFBundleIconName<\/key><string>AppIcon<\/string>/);
    assert.doesNotMatch(plist, /<key>SOCodeDevelopmentBuild<\/key>/);

    const expectedProdIcns = await readFile(prodIcnsPath);
    for (const variant of helperVariants) {
      const helperApp = join(app, "Contents/Frameworks", `${appName} Helper${variant}.app`);
      const helperRes = join(helperApp, "Contents/Resources");
      assert.equal(await exists(join(helperRes, "socode.icns")), true);
      assert.equal(await exists(join(helperRes, "socode-dev.icns")), false);
      assert.deepEqual(await readFile(join(helperRes, "socode.icns")), expectedProdIcns);
      const helperPlist = await readFile(join(helperApp, "Contents/Info.plist"), "utf8");
      assert.match(helperPlist, /<key>CFBundleIconFile<\/key><string>socode\.icns<\/string>/);
    }

    runCommand("codesign", ["--verify", "--deep", "--strict", app]);
  },
);
