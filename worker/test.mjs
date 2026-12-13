import assert from "node:assert/strict";
import test from "node:test";
import { address } from "./src/address.ts";

test("reads one sender", () => {
  for (const from of [
    "orders@eat.grubhub.com",
    "Grubhub <Orders@eat.grubhub.com>",
    '"Grubhub, Inc." <orders@eat.grubhub.com>',
    "<orders@eat.grubhub.com>",
  ]) {
    assert.equal(address(from), "orders@eat.grubhub.com", from);
  }
});

test("refuses anything else", () => {
  for (const from of [
    "",
    "x@evil.example, <orders@eat.grubhub.com>",
    "x@evil.example, orders@eat.grubhub.com",
    "<x@evil.example> <orders@eat.grubhub.com>",
    "orders@eat.grubhub.com <x@evil.example>, y",
  ]) {
    assert.equal(address(from), null, from);
  }
  assert.equal(address('"orders@eat.grubhub.com" <x@evil.example>'), "x@evil.example");
});
