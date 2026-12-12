import { describe, test } from "../test.mjs";
import assert from "node:assert";
import path from "path";
import posix from "path/posix";

describe("path.posix", () => {
  test("exists", () => {
    assert.strictEqual(posix, path.posix);
  });
});
