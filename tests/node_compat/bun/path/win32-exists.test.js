import { describe, test } from "../test.mjs";
import assert from "node:assert";
import path from "path";
import win32 from "path/win32";

describe("path.win32", () => {
  test("exists", () => {
    assert.strictEqual(win32, path.win32);
  });
});
