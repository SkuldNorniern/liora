// liora:self-hosted
(function () {
  var define = Object.defineProperty;
  var PromiseCtor = Promise;
  var reflectOwnKeys = Reflect.ownKeys;
  var reflectGetOwn = Reflect.getOwnPropertyDescriptor;
  var reflectDefine = Reflect.defineProperty;
  var reflectDelete = Reflect.deleteProperty;
  var reflectHas = Reflect.has;
  var reflectGet = Reflect.get;
  var preventExtensions = Object.preventExtensions;
  var objectIs = Object.is;
  var toStringTag = Symbol.toStringTag;
  var records = Object.create(null);
  var modules = Object.create(null);
  var states = new WeakMap();
  var tables = new WeakMap();
  var pending = Object.create(null);
  var nextRequest = 1;
  var asyncCounter = 0;
  var hidden = function (name, value) {
    define(globalThis, name, { value: value, writable: true, configurable: true });
  };

  var isObject = function (value) {
    return (typeof value === 'object' && value !== null) || typeof value === 'function';
  };

  var namespaceHandler = function (state) {
    var exported = function (key) {
      return typeof key === 'string' && key in state.getters;
    };
    var descriptor = function (key) {
      return { value: state.getters[key](), writable: true, enumerable: true, configurable: false };
    };
    var tag = { value: 'Module', writable: false, enumerable: false, configurable: false };
    return {
      get: function (target, key) {
        if (typeof key === 'symbol') return key === toStringTag ? 'Module' : undefined;
        return key in state.getters ? state.getters[key]() : undefined;
      },
      getOwnPropertyDescriptor: function (target, key) {
        if (typeof key === 'symbol') return key === toStringTag ? tag : undefined;
        return exported(key) ? descriptor(key) : undefined;
      },
      defineProperty: function (target, key, desc) {
        var current;
        if (typeof key === 'symbol') {
          if (key !== toStringTag) return false;
          current = tag;
        } else {
          if (!exported(key)) return false;
          current = descriptor(key);
        }
        if (desc.configurable === true) return false;
        if ('enumerable' in desc && desc.enumerable !== current.enumerable) return false;
        if ('get' in desc || 'set' in desc) return false;
        if ('writable' in desc && desc.writable !== current.writable) return false;
        if ('value' in desc) return objectIs(desc.value, current.value);
        return true;
      },
      has: function (target, key) {
        return typeof key === 'symbol' ? key === toStringTag : key in state.getters;
      },
      deleteProperty: function (target, key) {
        return typeof key === 'symbol' ? key !== toStringTag : !(key in state.getters);
      },
      set: function () { return false; },
      ownKeys: function () { return state.names.concat([toStringTag]); },
      getPrototypeOf: function () { return null; },
      setPrototypeOf: function (target, proto) { return proto === null; },
      isExtensible: function () { return false; },
      preventExtensions: function () { return true; }
    };
  };

  var dataValues = Object.create(null);
  var parseJson = JSON.parse;
  hidden('__liora_data_module', function (kind, url, text) {
    dataValues[url] = kind === 'json' ? parseJson(text) : text;
  });
  hidden('__liora_data_value', function (url) { return dataValues[url]; });
  hidden('__liora_modules', modules);
  hidden('__liora_readonly', Object.freeze(Object.create(null)));
  hidden('__liora_declare', function (url) {
    var target = Object.create(null);
    define(target, toStringTag, { value: 'Module' });
    var state = { locals: Object.create(null), getters: Object.create(null), names: [] };
    var ns = new Proxy(target, namespaceHandler(state));
    states.set(ns, { target: target, locals: state.locals, getters: state.getters, names: state.names, url: url, sealed: false });
    modules[url] = ns;
    return ns;
  });
  hidden('__liora_local', function (ns, name, getter) {
    states.get(ns).locals[name] = getter;
  });
  hidden('__liora_seal', function (ns, entries) {
    var state = states.get(ns);
    entries.forEach(function (entry) {
      var name = entry[0], target = entry[1], local = entry[2];
      var getter;
      if (local === null && entry[3]) {
        getter = function () { return deferNamespace(target); };
      } else if (local === null) {
        getter = function () { return modules[target]; };
      } else {
        getter = states.get(modules[target]).locals[local];
      }
      state.getters[name] = getter;
      state.names.push(name);
      define(state.target, name, { value: undefined, writable: true, enumerable: true, configurable: false });
    });
    preventExtensions(state.target);
    state.sealed = true;
    var waiting = deferredTargets[state.url];
    if (waiting !== undefined) fillDeferred(waiting, state);
  });

  hidden('__liora_make_meta', function (url, table) {
    var meta = Object.create(null);
    meta.url = url;
    meta.resolve = { resolve: function (specifier) {
      var key = String(specifier);
      if (Object.prototype.hasOwnProperty.call(table, key)) return table[key];
      if (typeof URL === 'function' && (/^\.{0,2}\//.test(key) || /^[A-Za-z][A-Za-z0-9+.-]*:/.test(key))) return new URL(key, url).href;
      throw new TypeError("Failed to resolve module specifier '" + key + "'");
    } }.resolve;
    tables.set(meta, table);
    return meta;
  });
  hidden('__liora_meta', undefined);


  var deferredTargets = Object.create(null);
  var deferredNamespaces = Object.create(null);

  var fillDeferred = function (deferred, state) {
    state.names.forEach(function (name) {
      if (name === 'then') return;
      define(deferred.target, name, { value: undefined, writable: true, enumerable: true, configurable: false });
    });
    preventExtensions(deferred.target);
  };

  var readyForSync = function (m, seen) {
    if (seen.indexOf(m) >= 0) return true;
    seen.push(m);
    if (m.status === 'evaluated') return true;
    if (m.status !== 'linked' || m.hasAwait) return false;
    return m.requested.every(function (url) { return readyForSync(records[url], seen); });
  };

  var evaluateSync = function (m) {
    var root = m.cycleRoot || m;
    if (m.status !== 'evaluated') {
      if (!readyForSync(m, [])) throw new TypeError('The deferred module is not ready to be evaluated synchronously');
      evaluate(m);
      root = m.cycleRoot || m;
    }
    if (root.failed) throw root.error;
    if (m.failed) throw m.error;
  };

  var deferredHandler = function (url, state) {
    var real = modules[url];
    var symbolLike = function (key) { return typeof key === 'symbol' || key === 'then'; };
    var ensure = function () { evaluateSync(records[url]); };
    var tag = { value: 'Deferred Module', writable: false, enumerable: false, configurable: false };
    return {
      get: function (target, key) {
        if (symbolLike(key)) return key === toStringTag ? 'Deferred Module' : undefined;
        ensure();
        return reflectGet(real, key);
      },
      getOwnPropertyDescriptor: function (target, key) {
        if (symbolLike(key)) return key === toStringTag ? tag : undefined;
        ensure();
        return reflectGetOwn(real, key);
      },
      defineProperty: function (target, key, desc) {
        if (symbolLike(key)) return key === toStringTag && desc.configurable !== true && desc.enumerable !== true && desc.writable !== true && (!('value' in desc) || desc.value === 'Deferred Module') && !('get' in desc) && !('set' in desc);
        ensure();
        return reflectDefine(real, key, desc);
      },
      has: function (target, key) {
        if (symbolLike(key)) return key === toStringTag;
        ensure();
        return reflectHas(real, key);
      },
      deleteProperty: function (target, key) {
        if (symbolLike(key)) return key !== toStringTag;
        ensure();
        return reflectDelete(real, key);
      },
      set: function () { return false; },
      ownKeys: function () {
        ensure();
        return reflectOwnKeys(real);
      },
      getPrototypeOf: function () { return null; },
      setPrototypeOf: function (target, proto) { return proto === null; },
      isExtensible: function () { return false; },
      preventExtensions: function () { return true; }
    };
  };

  var deferNamespace = function (url) {
    var existing = deferredNamespaces[url];
    if (existing !== undefined) return existing;
    var target = Object.create(null);
    define(target, toStringTag, { value: 'Deferred Module' });
    var holder = { target: target };
    var proxy = new Proxy(target, deferredHandler(url));
    deferredNamespaces[url] = proxy;
    deferredTargets[url] = holder;
    var state = states.get(modules[url]);
    if (state.sealed) fillDeferred(holder, state);
    return proxy;
  };
  hidden('__liora_defer', function (ns) { return deferNamespace(states.get(ns).url); });

  var capability = function () {
    var cap = { state: 'pending' };
    cap.promise = new PromiseCtor(function (resolve, reject) {
      cap.resolve = function (value) { cap.state = 'fulfilled'; resolve(value); };
      cap.reject = function (reason) { cap.state = 'rejected'; cap.reason = reason; reject(reason); };
    });
    cap.promise.then(undefined, function () {});
    return cap;
  };

  hidden('__liora_record', function (url, generator, hasAwait, requested, linked, deferred) {
    var ready = !hasAwait;
    var waitFor = function () {
      var self = records[url];
      self.ready = true;
    };
    if (hasAwait) linked.then(waitFor, waitFor);
    records[url] = {
      url: url, generator: generator, hasAwait: hasAwait, requested: requested, evalOrder: deferred || [],
      status: 'linked', dfsIndex: 0, ancestorIndex: 0, pendingDeps: 0, asyncOrder: null,
      parents: [], cycleRoot: null, failed: false, error: undefined, capability: null,
      ready: ready, linked: linked
    };
  });

  var execute = function (m) {
    m.generator.next();
  };

  var executeAsync = function (m) {
    m.generator.next().then(function () { asyncFulfilled(m); }, function (error) { asyncRejected(m, error); });
  };

  var gather = function (m, list) {
    m.parents.forEach(function (parent) {
      if (list.indexOf(parent) < 0 && !parent.cycleRoot.failed) {
        parent.pendingDeps--;
        if (parent.pendingDeps === 0) {
          list.push(parent);
          if (!parent.hasAwait) gather(parent, list);
        }
      }
    });
  };

  var asyncFulfilled = function (m) {
    if (m.status === 'evaluated') return;
    m.asyncOrder = 'done';
    m.status = 'evaluated';
    if (m.capability) m.capability.resolve(undefined);
    var list = [];
    gather(m, list);
    list.sort(function (a, b) { return a.asyncOrder - b.asyncOrder; });
    list.forEach(function (next) {
      if (next.status === 'evaluated') return;
      if (next.hasAwait) {
        executeAsync(next);
        return;
      }
      try {
        execute(next);
      } catch (error) {
        asyncRejected(next, error);
        return;
      }
      next.status = 'evaluated';
      next.asyncOrder = 'done';
      if (next.capability) next.capability.resolve(undefined);
    });
  };

  var asyncRejected = function (m, error) {
    if (m.status === 'evaluated') return;
    m.failed = true;
    m.error = error;
    m.status = 'evaluated';
    m.asyncOrder = 'done';
    if (m.capability) m.capability.reject(error);
    m.parents.forEach(function (parent) { asyncRejected(parent, error); });
  };

  var gatherAsync = function (m, seen, out) {
    if (seen.indexOf(m) >= 0) return;
    seen.push(m);
    if (m.status === 'evaluated' || m.status === 'evaluating-async') return;
    if (m.hasAwait) {
      out.push(m);
      return;
    }
    m.requested.forEach(function (url) { gatherAsync(records[url], seen, out); });
  };

  var inner = function (m, stack, index) {
    if (m.status === 'evaluating-async' || m.status === 'evaluated') {
      if (!m.failed) return index;
      throw m.error;
    }
    if (m.status === 'evaluating') return index;
    m.status = 'evaluating';
    m.dfsIndex = index;
    m.ancestorIndex = index;
    m.pendingDeps = 0;
    index++;
    stack.push(m);
    var dependencies = [];
    m.evalOrder.forEach(function (entry) {
      var required = records[entry[0]];
      if (!entry[1]) {
        if (dependencies.indexOf(required) < 0) dependencies.push(required);
        return;
      }
      var more = [];
      gatherAsync(required, [], more);
      more.forEach(function (extra) { if (dependencies.indexOf(extra) < 0) dependencies.push(extra); });
    });
    dependencies.forEach(function (required) {
      index = inner(required, stack, index);
      if (required.status === 'evaluating') {
        m.ancestorIndex = Math.min(m.ancestorIndex, required.ancestorIndex);
      } else {
        required = required.cycleRoot || required;
        if (required.failed) throw required.error;
      }
      if (typeof required.asyncOrder === 'number') {
        m.pendingDeps++;
        required.parents.push(m);
      }
    });
    if (m.pendingDeps > 0 || m.hasAwait) {
      m.asyncOrder = ++asyncCounter;
      if (m.pendingDeps === 0) executeAsync(m);
    } else {
      execute(m);
    }
    if (m.ancestorIndex === m.dfsIndex) {
      var done = false;
      while (!done) {
        var popped = stack.pop();
        popped.status = typeof popped.asyncOrder === 'number' ? 'evaluating-async' : 'evaluated';
        popped.cycleRoot = m;
        done = popped === m;
      }
    }
    return index;
  };

  var evaluate = function (m) {
    if (m.status === 'evaluating-async' || m.status === 'evaluated') m = m.cycleRoot || m;
    if (m.capability) return m.capability.promise;
    var cap = m.capability = capability();
    var stack = [];
    try {
      inner(m, stack, 0);
    } catch (error) {
      stack.forEach(function (s) { s.status = 'evaluated'; s.failed = true; s.error = error; });
      cap.reject(error);
      return cap.promise;
    }
    if (typeof m.asyncOrder !== 'number') cap.resolve(undefined);
    return cap.promise;
  };

  // An async module's body starts only once its generator waits at the end of linking.
  var unready = function (m, seen, out) {
    if (seen.indexOf(m) >= 0) return;
    seen.push(m);
    if (!m.ready) out.push(m.linked);
    if (m.status === 'linked') m.requested.forEach(function (url) { unready(records[url], seen, out); });
  };

  var evaluateLinked = function (m) {
    var waits = [];
    unready(m, [], waits);
    if (waits.length === 0) return evaluate(m);
    var cap = capability();
    var remaining = waits.length;
    var settleWait = function () {
      remaining--;
      if (remaining === 0) evaluate(m).then(cap.resolve, cap.reject);
    };
    waits.forEach(function (wait) { wait.then(settleWait, settleWait); });
    return cap.promise;
  };

  hidden('__liora_evaluate', function (url) { return evaluateLinked(records[url]); });
  hidden('__liora_failure', function (url) {
    var m = records[url];
    var cap = m && (m.cycleRoot || m).capability;
    if (cap && cap.state === 'rejected') throw cap.reason;
  });

  var attributesOf = function (options) {
    if (options === undefined) return undefined;
    if (!isObject(options)) throw new TypeError('The second argument of import() must be an object');
    var attributes = options.with;
    if (attributes === undefined) return undefined;
    if (!isObject(attributes)) throw new TypeError("The 'with' option of import() must be an object");
    var entries = [];
    reflectOwnKeys(attributes).forEach(function (key) {
      if (typeof key !== 'string') return;
      var desc = reflectGetOwn(attributes, key);
      if (desc !== undefined && desc.enumerable) entries.push([key, attributes[key]]);
    });
    entries.forEach(function (entry) {
      if (typeof entry[1] !== 'string') throw new TypeError('Import attribute values must be strings');
    });
    return entries;
  };

  var importer = function (phase) {
    return function (specifier, meta, options) {
      var cap = capability();
      try {
        var key = `${specifier}`;
        var attributes = arguments.length > 2 ? attributesOf(options) : undefined;
        var type = '';
        if (attributes !== undefined) {
          attributes.forEach(function (entry) {
            if (entry[0] !== 'type') throw new SyntaxError("Unsupported import attribute '" + entry[0] + "'");
            if (entry[1] !== 'json' && entry[1] !== 'text') throw new SyntaxError("Unsupported import attribute type '" + entry[1] + "'");
            type = entry[1];
          });
        }
        var referrer = meta && meta.url ? meta.url : '';
        var table = meta && tables.get(meta);
        var url = table && Object.prototype.hasOwnProperty.call(table, key) ? table[key] : key;
        var identity = type === '' ? url : url + '#type=' + type;
        var linked = records[identity];
        if (linked !== undefined) {
          settle(cap, identity, phase);
          return cap.promise;
        }
        var id = nextRequest++;
        pending[id] = { cap: cap, phase: phase, type: type };
        if (!__liora_host_import(key, referrer, id, type)) {
          delete pending[id];
          cap.reject(new TypeError('Cannot find module ' + key));
        }
      } catch (error) {
        cap.reject(error);
      }
      return cap.promise;
    };
  };

  var settle = function (cap, url, phase) {
    if (phase === 'source') {
      cap.reject(new SyntaxError('The module has no source phase'));
      return;
    }
    var ns = modules[url];
    if (phase === 'defer') {
      var waits = [];
      gatherAsync(records[url], [], waits);
      var all = waits.map(function (m) { return evaluateLinked(m); });
      PromiseCtor.all(all).then(function () { cap.resolve(deferNamespace(url)); }, function (error) { cap.reject(error); });
      return;
    }
    evaluateLinked(records[url]).then(function () { cap.resolve(ns); }, function (error) { cap.reject(error); });
  };

  hidden('__liora_dynamic_import', importer('evaluation'));
  hidden('__liora_import_defer', importer('defer'));
  hidden('__liora_import_source', importer('source'));
  hidden('__liora_settle', function (id, url, kind, message) {
    var entry = pending[id];
    if (entry === undefined) return;
    delete pending[id];
    if (kind !== undefined) {
      var ErrorType = kind === 'SyntaxError' ? SyntaxError : TypeError;
      entry.cap.reject(new ErrorType(String(message)));
      return;
    }
    settle(entry.cap, entry.type === '' ? url : url + '#type=' + entry.type, entry.phase);
  });
  hidden('__liora_request_type', function (id) {
    var entry = pending[id];
    return entry === undefined ? '' : entry.type;
  });
})();
