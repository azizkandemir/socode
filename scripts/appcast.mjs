#!/usr/bin/env node
// Adds a release to the Sparkle appcast (docs/native/release.md, "The
// appcast"). Release CI downloads the feed from updates.socode.dev, runs this
// and uploads the result with PUT /v1/appcast.
//
//   node scripts/appcast.mjs --feed current.xml --version 0.1.0 \
//     --description-file description.html --enclosure-file SOCode-0.1.0-arm64.dmg.sparkle \
//     [--critical] [--repo socodehq/socode] > appcast.xml
//
// --description-file holds the item's description (`socode-whats-new appcast`
// prints it: the highlights as an HTML list); --enclosure-file holds the
// `sparkle:edSignature="…" length="…"` attributes scripts/release-macos.sh
// wrote. An item of the same version is replaced, so a rerun of a release
// does not list it twice. Items stay newest first.
import { readFileSync } from "node:fs";
import { pathToFileURL } from "node:url";

export const EMPTY_FEED = `<?xml version="1.0" encoding="utf-8"?>
<rss version="2.0" xmlns:sparkle="http://www.andymatuschak.org/xml-namespaces/sparkle">
  <channel>
    <title>SOCode</title>
    <link>https://updates.socode.dev/appcast.xml</link>
    <language>en</language>
  </channel>
</rss>
`;

const VERSION = /^\d+\.\d+\.\d+$/;
const ENCLOSURE = /^sparkle:edSignature="[A-Za-z0-9+/=]+" length="\d+"$/;

/** Escapes text for an XML element or attribute. */
function escape(text) {
  return text
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;");
}

/** The appcast `<item>` of one release, indented for the channel. */
export function releaseItem({ version, description, enclosure, critical = false, repo = "socodehq/socode" }) {
  if (!VERSION.test(version)) throw new Error(`not a release version: ${version}`);
  const attributes = enclosure.trim();
  if (!ENCLOSURE.test(attributes)) throw new Error(`not Sparkle enclosure attributes: ${attributes}`);
  const html = description.trim();
  if (html.includes("]]>")) throw new Error("the description cannot contain ]]>");
  const tag = `v${version}`;
  const dmg = `https://github.com/${repo}/releases/download/${tag}/SOCode-${version}-arm64.dmg`;
  const lines = [
    "    <item>",
    `      <title>SOCode ${escape(version)}</title>`,
    `      <sparkle:version>${version}</sparkle:version>`,
    `      <sparkle:shortVersionString>${version}</sparkle:shortVersionString>`,
    `      <sparkle:releaseNotesLink>https://github.com/${repo}/releases/tag/${tag}</sparkle:releaseNotesLink>`,
    `      <pubDate>${new Date().toUTCString()}</pubDate>`,
    `      <description><![CDATA[${html}]]></description>`,
    "      <sparkle:minimumSystemVersion>14.0</sparkle:minimumSystemVersion>",
    "      <sparkle:hardwareRequirements>arm64</sparkle:hardwareRequirements>",
  ];
  if (critical) lines.push("      <sparkle:criticalUpdate></sparkle:criticalUpdate>");
  lines.push(
    `      <enclosure url="${escape(dmg)}" ${attributes} type="application/octet-stream"/>`,
    "    </item>",
  );
  return lines.join("\n");
}

/** `feed` with `item` as its first item, without any older item of `version`. */
export function addRelease(feed, version, item) {
  const text = feed.trim() === "" ? EMPTY_FEED : feed;
  if (!text.includes("<channel>") || !text.includes("</channel>")) {
    throw new Error("the feed has no <channel> element");
  }
  const marker = `<sparkle:version>${version}</sparkle:version>`;
  const kept = text.replace(/[ \t]*<item>[\s\S]*?<\/item>[ \t]*\r?\n?/g, (block) =>
    block.includes(marker) ? "" : block,
  );
  const firstItem = kept.search(/[ \t]*<item>/);
  if (firstItem >= 0) {
    return `${kept.slice(0, firstItem)}${item}\n${kept.slice(firstItem)}`;
  }
  const end = kept.lastIndexOf("</channel>");
  const lineStart = kept.lastIndexOf("\n", end) + 1;
  return `${kept.slice(0, lineStart)}${item}\n${kept.slice(lineStart)}`;
}

function parseArgs(argv) {
  const options = { critical: false, repo: "socodehq/socode" };
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    const value = () => {
      const next = argv[++i];
      if (next === undefined) throw new Error(`${arg} needs a value`);
      return next;
    };
    switch (arg) {
      case "--feed": options.feed = value(); break;
      case "--version": options.version = value(); break;
      case "--description-file": options.descriptionFile = value(); break;
      case "--enclosure-file": options.enclosureFile = value(); break;
      case "--repo": options.repo = value(); break;
      case "--critical": options.critical = true; break;
      default: throw new Error(`unknown option: ${arg}`);
    }
  }
  for (const key of ["feed", "version", "descriptionFile", "enclosureFile"]) {
    if (!options[key]) throw new Error(`missing --${key.replace(/[A-Z]/g, (c) => `-${c.toLowerCase()}`)}`);
  }
  return options;
}

if (import.meta.url === pathToFileURL(process.argv[1] ?? "").href) {
  try {
    const options = parseArgs(process.argv.slice(2));
    const item = releaseItem({
      version: options.version,
      description: readFileSync(options.descriptionFile, "utf8"),
      enclosure: readFileSync(options.enclosureFile, "utf8"),
      critical: options.critical,
      repo: options.repo,
    });
    process.stdout.write(addRelease(readFileSync(options.feed, "utf8"), options.version, item));
  } catch (error) {
    console.error(`appcast: ${error.message}`);
    process.exit(1);
  }
}
