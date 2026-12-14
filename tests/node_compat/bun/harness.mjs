import { mkdirSync, mkdtempSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';

export const isWindows = process.platform === 'win32';
export const isLinux = process.platform === 'linux';
export const isMacOS = process.platform === 'darwin';
export const isPosix = !isWindows;
export const bunExe = () => process.execPath;
export const bunEnv = { ...process.env };
export const gc = globalThis.gc;
export const withoutAggressiveGC = callback => callback();
export const tmpdirSync = () => mkdtempSync(join(tmpdir(), 'fixture-'));

export function tempDirWithFiles(name, files) {
  const directory = mkdtempSync(join(tmpdir(), name + '-'));
  function writeFiles(root, contents) {
    for (const [name, data] of Object.entries(contents)) {
      const target = join(root, name);
      if (data && typeof data === 'object' && !ArrayBuffer.isView(data)) {
        mkdirSync(target, { recursive: true });
        writeFiles(target, data);
      } else {
        mkdirSync(dirname(target), { recursive: true });
        writeFileSync(target, data);
      }
    }
  }
  writeFiles(directory, files);
  return directory;
}
