import Bun from './compat.cjs';

export const { spawn, spawnSync, which, ArrayBufferSink, file, sleep, sleepSync, inspect,
  fileURLToPath, pathToFileURL, gc, argv, stdout } = Bun;
export default Bun;
