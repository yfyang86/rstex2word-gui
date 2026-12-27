// find.js — pure matching helpers (buildRe / computeMatches / expandReplacement)
const test = require("node:test");
const assert = require("node:assert");
const { _pure } = require("../../ui/find.js");
const { buildRe, computeMatches, expandReplacement, escapeRe, replaceMatches } = _pure;

test("plain text: case and whole-word options", () => {
  const text = "Foo foo food FOO";
  assert.deepEqual(
    computeMatches(text, buildRe("foo", {}).re),
    [[0, 3], [4, 7], [8, 11], [13, 16]]
  );
  assert.deepEqual(
    computeMatches(text, buildRe("foo", { caseSensitive: true }).re),
    [[4, 7], [8, 11]]     // lowercase only: "foo" and the one inside "food"
  );
  // whole word excludes "food"
  assert.deepEqual(
    computeMatches(text, buildRe("foo", { wholeWord: true }).re),
    [[0, 3], [4, 7], [13, 16]]
  );
});

test("plain text is regex-escaped", () => {
  assert.equal(escapeRe("a.b*c"), "a\\.b\\*c");
  const re = buildRe("x.y", {}).re;
  assert.deepEqual(computeMatches("xay x.y", re), [[4, 7]]);
});

test("regex mode: patterns, groups, bad patterns", () => {
  const re = buildRe("\\d+", { regex: true }).re;
  assert.deepEqual(computeMatches("ab 12 c 345", re), [[3, 5], [8, 11]]);
  // bad pattern -> readable error, no RegExp
  const bad = buildRe("[unclosed", { regex: true });
  assert.equal(bad.re, null);
  assert.match(bad.error, /bad regex/);
});

test("replacement: literal in plain mode, $groups in regex mode", () => {
  // plain: "$&" has no meaning
  assert.equal(expandReplacement("foo", null, "$&x", false), "$&x");
  // regex: groups substitute
  const re = /(\w+)=(\w+)/;
  assert.equal(expandReplacement("a=b", re, "$2=$1", true), "b=a");
});

test("empty matches advance (no infinite loop)", () => {
  const re = buildRe("x*", { regex: true }).re;
  const ms = computeMatches("ab", re);
  assert.ok(ms.length >= 2, `${ms.length} matches`);
  for (const [s, e] of ms) assert.ok(e > s || e === s, "pair sane");
});

test("match cap holds for pathological input", () => {
  const re = buildRe("a", { regex: true }).re;
  const ms = computeMatches("a".repeat(50_000), re);
  assert.equal(ms.length, 5000);   // MAX_MATCHES clamp
});

test("replace all honours whole word and match case; plain text is literal", () => {
  const text = "cat Cat category concatenate";
  const word = buildRe("cat", { wholeWord: true }).re;
  assert.equal(replaceMatches(text, word, "dog", false), "dog dog category concatenate");
  const both = buildRe("cat", { wholeWord: true, caseSensitive: true }).re;
  assert.equal(replaceMatches(text, both, "$&1", false), "$&1 Cat category concatenate");
  const re = buildRe("c(a)t", { regex: true, caseSensitive: true }).re;
  assert.equal(replaceMatches("cat", re, "$1$1", true), "aa");
});
