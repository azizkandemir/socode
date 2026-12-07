import { test } from "node:test";
import assert from "node:assert/strict";
import { addRelease, EMPTY_FEED, releaseItem } from "./appcast.mjs";

const enclosure = 'sparkle:edSignature="c2lnbmF0dXJl+/A=" length="182000000"\n';
const description = "<ul><li>Updates arrive in a card</li><li>Search &amp; replace</li></ul>\n";

const item = (version, extra = {}) => releaseItem({ version, description, enclosure, ...extra });
const items = (feed) => [...feed.matchAll(/<sparkle:version>([^<]+)<\/sparkle:version>/g)].map((m) => m[1]);

test("an item carries everything the app and Sparkle read", () => {
  const xml = item("0.2.0");
  assert.match(xml, /<title>SOCode 0\.2\.0<\/title>/);
  assert.match(xml, /<sparkle:shortVersionString>0\.2\.0<\/sparkle:shortVersionString>/);
  assert.match(xml, /<sparkle:releaseNotesLink>https:\/\/github\.com\/socodehq\/socode\/releases\/tag\/v0\.2\.0</);
  assert.match(xml, /<description><!\[CDATA\[<ul><li>Updates arrive in a card<\/li><li>Search &amp; replace<\/li><\/ul>\]\]><\/description>/);
  assert.match(xml, /<sparkle:minimumSystemVersion>14\.0</);
  assert.match(xml, /<sparkle:hardwareRequirements>arm64</);
  assert.match(
    xml,
    /<enclosure url="https:\/\/github\.com\/socodehq\/socode\/releases\/download\/v0\.2\.0\/SOCode-0\.2\.0-arm64\.dmg" sparkle:edSignature="c2lnbmF0dXJl\+\/A=" length="182000000" type="application\/octet-stream"\/>/,
  );
  assert.doesNotMatch(xml, /criticalUpdate/);
  assert.match(item("0.2.0", { critical: true }), /<sparkle:criticalUpdate><\/sparkle:criticalUpdate>/);
});

test("bad inputs are refused", () => {
  assert.throws(() => item("0.2.0-beta.1"), /release version/);
  assert.throws(() => item("v0.2.0"), /release version/);
  assert.throws(() => releaseItem({ version: "0.2.0", description, enclosure: "oops" }), /enclosure/);
  assert.throws(() => releaseItem({ version: "0.2.0", description: "a]]>b", enclosure }), /\]\]>/);
  assert.throws(() => addRelease("<rss></rss>", "0.2.0", item("0.2.0")), /channel/);
});

test("the first release goes into the empty feed, or into no feed at all", () => {
  for (const feed of [EMPTY_FEED, ""]) {
    const out = addRelease(feed, "0.1.0", item("0.1.0"));
    assert.deepEqual(items(out), ["0.1.0"]);
    assert.ok(out.indexOf("<item>") < out.indexOf("</channel>"));
    assert.ok(out.trim().endsWith("</rss>"));
  }
});

test("newer releases go on top and a rerun replaces its own item", () => {
  let feed = addRelease(EMPTY_FEED, "0.1.0", item("0.1.0"));
  feed = addRelease(feed, "0.2.0", item("0.2.0"));
  feed = addRelease(feed, "0.3.0", item("0.3.0"));
  assert.deepEqual(items(feed), ["0.3.0", "0.2.0", "0.1.0"]);

  const rerun = addRelease(feed, "0.3.0", item("0.3.0", { critical: true }));
  assert.deepEqual(items(rerun), ["0.3.0", "0.2.0", "0.1.0"]);
  assert.equal(rerun.match(/criticalUpdate/g)?.length, 2);
  assert.equal(rerun.match(/<item>/g)?.length, 3);
  // The rest of the feed is left as it was.
  assert.ok(rerun.startsWith(EMPTY_FEED.slice(0, EMPTY_FEED.indexOf("  </channel>"))));
});
