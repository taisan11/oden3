(function (modules) {
  return function (builtins, kResistStopPropagation) {
    const cache = Object.create(null);
    const externals = {
      buffer: builtins.buffer,
      'safe-buffer': builtins.buffer,
      events: builtins.events,
      'process/': builtins.process,
      'oden3:event-target': { kResistStopPropagation },
    };
    function load(id) {
      if (Object.hasOwn(cache, id)) return cache[id].exports;
      const factory = modules[id];
      if (!factory) throw new Error('Missing vendored module: ' + id);
      const module = cache[id] = { exports: {} };
      factory((name) => {
        if (name === 'string_decoder/') return builtins.string_decoder;
        if (Object.hasOwn(externals, name)) return externals[name];
        const path = id.split('/').slice(0, -1);
        for (const component of name.split('/')) {
          if (component === '..') path.pop();
          else if (component !== '.') path.push(component);
        }
        return load(path.join('/') + (name.endsWith('.js') ? '' : '.js'));
      }, module, module.exports);
      return module.exports;
    }
    builtins.string_decoder = load('string_decoder/lib/string_decoder.js');
    builtins.stream = load('readable-stream/lib/stream.js');
    const finished = builtins.stream.finished;
    const { AsyncResource } = builtins.async_hooks;
    builtins.stream.finished = function finishedWithContext(stream, options, callback) {
      if (arguments.length === 2) {
        return finished(stream, typeof options === 'function' ? AsyncResource.bind(options, 'STREAM_END_OF_STREAM') : options);
      }
      return finished(stream, options,
        typeof callback === 'function' ? AsyncResource.bind(callback, 'STREAM_END_OF_STREAM') : callback);
    };
    const customPromisify = builtins.util.promisify.custom;
    Object.defineProperty(builtins.stream.finished, customPromisify,
      Object.getOwnPropertyDescriptor(finished, customPromisify));
    builtins['stream/promises'] = builtins.stream.promises;
  };
})
