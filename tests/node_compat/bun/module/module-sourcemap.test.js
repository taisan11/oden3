import shim from "../shim.cjs";
import { createRequire } from "node:module";

const { test, expect } = shim;
const require = createRequire(import.meta.url);

test("SourceMap is available from node:module", () => {
  const module = require("node:module");
  expect(module.SourceMap !== undefined).toBe(true);
  expect(typeof module.SourceMap).toBe("function");
});

test("SourceMap from require('module') works", () => {
  const module = require("module");
  expect(module.SourceMap !== undefined).toBe(true);
  expect(typeof module.SourceMap).toBe("function");
});

test("Can create SourceMap instance from node:module", () => {
  const { SourceMap } = require("node:module");
  const payload = {
    version: 3,
    sources: ["test.js"],
    names: [],
    mappings: "AAAA",
  };

  const sourceMap = new SourceMap(payload);
  expect(sourceMap instanceof SourceMap).toBe(true);
  expect(sourceMap.payload).toEqual(payload);
});
