// The WebAssembly JavaScript API, over the native primitives in liora_wasm.
// Values cross as [tag, value] pairs: 0 i32, 1 i64 (decimal text), 2 f32,
// 3 f64, 4 reference (a function address, or null).
(function () {
  var N = liora_wasm;

  function tagOf(type) {
    var tags = { i32: 0, i64: 1, f32: 2, f64: 3, funcref: 4, anyfunc: 4, externref: 4 };
    if (!(type in tags)) throw new TypeError("invalid value type " + type);
    return tags[type];
  }

  function define(target, name, value) {
    Object.defineProperty(target, name, { value: value, writable: true, configurable: true, enumerable: false });
  }

  // Exported function wrappers by address, and the address of each wrapper.
  var wrapperByAddress = new Map();
  var addressByWrapper = new Map();
  // Host functions by id: the JS function and its signature tags.
  var hosts = [];
  // JS objects for memories, tables, and globals, by address.
  var memories = new Map(), tables = new Map(), globals = new Map();
  var memoryAddress = new Map(), tableAddress = new Map(), globalAddress = new Map();

  function fail(message) {
    var match = /^(CompileError|LinkError|RuntimeError): ([\s\S]*)$/.exec(message);
    if (match) {
      if (match[1] === "CompileError") throw new CompileError(match[2]);
      if (match[1] === "LinkError") throw new LinkError(match[2]);
      throw new RuntimeError(match[2]);
    }
    throw new Error(message);
  }

  function toTagged(tag, value) {
    if (tag === 0) return [0, Number(value) | 0];
    if (tag === 1) return [1, String(BigInt(value))];
    if (tag === 2) return [2, Math.fround(Number(value))];
    if (tag === 3) return [3, Number(value)];
    if (value === null) return [4, null];
    var address = addressByWrapper.get(value);
    if (address === undefined) throw new TypeError("reference values must be exported WebAssembly functions or null");
    return [4, address];
  }

  function fromTagged(tagged) {
    var tag = tagged[0], value = tagged[1];
    if (tag === 1) return BigInt(value);
    if (tag === 4) return value === null ? null : wrapperFor(value, "");
    return value;
  }

  function wrapperFor(address, name) {
    var known = wrapperByAddress.get(address);
    if (known) return known;
    var types = N.funcType(address);
    var params = types[0], results = types[1];
    var wrapper = function () {
      var tagged = [];
      for (var i = 0; i < params.length; i++) tagged.push(toTagged(params[i], arguments[i]));
      return runCall(N.start(address, tagged), results);
    };
    Object.defineProperty(wrapper, "name", { value: name, configurable: true });
    Object.defineProperty(wrapper, "length", { value: params.length, configurable: true });
    wrapperByAddress.set(address, wrapper);
    addressByWrapper.set(wrapper, address);
    return wrapper;
  }

  // Runs a call to completion, answering host functions on the way.
  function runCall(handle, results) {
    for (;;) {
      var step = N.run(handle);
      if (step[0] === 0) {
        var values = step[1].map(fromTagged);
        if (results.length === 0) return undefined;
        if (results.length === 1) return values[0];
        return values;
      }
      if (step[0] === 1) throw new RuntimeError(step[1]);
      var host = hosts[step[1]];
      var args = step[2].map(fromTagged);
      var result = host.fn.apply(undefined, args);
      var out = [];
      if (host.results.length === 1) out.push(toTagged(host.results[0], result));
      else if (host.results.length > 1) {
        var list = Array.from(result);
        for (var i = 0; i < host.results.length; i++) out.push(toTagged(host.results[i], list[i]));
      }
      N.resume(handle, out);
    }
  }

  function bytesOf(source) {
    return source;
  }

  function compileBytes(bytes) {
    var handle = N.compile(bytesOf(bytes));
    if (typeof handle === "string") fail(handle);
    return handle;
  }

  class CompileError extends Error {
    constructor(message) { super(message); this.name = "CompileError"; }
  }
  class LinkError extends Error {
    constructor(message) { super(message); this.name = "LinkError"; }
  }
  class RuntimeError extends Error {
    constructor(message) { super(message); this.name = "RuntimeError"; }
  }

  class Module {
    constructor(bytes) {
      define(this, "_handle", compileBytes(bytes));
    }
    static exports(module) {
      var info = N.moduleInfo(module._handle);
      return info[1].map(function (e) { return { name: e[0], kind: e[1] }; });
    }
    static imports(module) {
      var info = N.moduleInfo(module._handle);
      return info[0].map(function (e) { return { module: e[0], name: e[1], kind: e[2] }; });
    }
  }

  class Memory {
    constructor(descriptor) {
      var max = descriptor.maximum === undefined ? -1 : descriptor.maximum;
      var address = N.memoryNew(descriptor.initial | 0, max | 0);
      define(this, "_address", address);
      memories.set(address, this);
      memoryAddress.set(this, address);
    }
    get buffer() { return N.memoryBuffer(this._address); }
    grow(delta) {
      var old = N.memoryGrow(this._address, delta | 0);
      if (old < 0) throw new RangeError("WebAssembly.Memory.grow(): Maximum memory size exceeded");
      return old;
    }
  }

  class Table {
    constructor(descriptor) {
      var max = descriptor.maximum === undefined ? -1 : descriptor.maximum;
      var address = N.tableNew(tagOf(descriptor.element), descriptor.initial | 0, max | 0);
      define(this, "_address", address);
      tables.set(address, this);
      tableAddress.set(this, address);
    }
    get length() { return N.tableLength(this._address); }
    get(index) {
      var tagged = N.tableGet(this._address, index | 0);
      if (tagged === undefined) throw new RangeError("WebAssembly.Table.get(): invalid address " + index);
      return fromTagged(tagged);
    }
    set(index, value) {
      if (!N.tableSet(this._address, index | 0, toTagged(4, value === undefined ? null : value))) {
        throw new RangeError("WebAssembly.Table.set(): invalid address " + index);
      }
    }
    grow(delta, value) {
      var old = N.tableGrow(this._address, delta | 0, toTagged(4, value === undefined ? null : value));
      if (old < 0) throw new RangeError("WebAssembly.Table.grow(): failed to grow table");
      return old;
    }
  }

  class Global {
    constructor(descriptor, value) {
      var tag = tagOf(descriptor.value);
      var initial = value === undefined ? (tag === 1 ? 0 : 0) : value;
      var address = N.globalNew(tag, !!descriptor.mutable, toTagged(tag, initial));
      define(this, "_address", address);
      define(this, "_mutable", !!descriptor.mutable);
      globals.set(address, this);
      globalAddress.set(this, address);
    }
    get value() { return fromTagged(N.globalGet(this._address)[2]); }
    set value(value) {
      if (!this._mutable) throw new TypeError("WebAssembly.Global.value: the global is immutable");
      var info = N.globalGet(this._address);
      N.globalSet(this._address, toTagged(info[0], value));
    }
    valueOf() { return this.value; }
  }

  function memoryFor(address) {
    return memories.get(address) || (function () {
      var m = Object.create(Memory.prototype);
      define(m, "_address", address);
      memories.set(address, m);
      memoryAddress.set(m, address);
      return m;
    })();
  }

  function tableFor(address) {
    return tables.get(address) || (function () {
      var t = Object.create(Table.prototype);
      define(t, "_address", address);
      tables.set(address, t);
      tableAddress.set(t, address);
      return t;
    })();
  }

  function globalFor(address) {
    return globals.get(address) || (function () {
      var g = Object.create(Global.prototype);
      var info = N.globalGet(address);
      define(g, "_address", address);
      define(g, "_mutable", info[1]);
      globals.set(address, g);
      globalAddress.set(g, address);
      return g;
    })();
  }

  class Instance {
    constructor(module, importObject) {
      var infos = N.moduleInfo(module._handle)[0];
      var externs = [];
      for (var i = 0; i < infos.length; i++) {
        var info = infos[i];
        if (importObject === undefined) throw new TypeError("WebAssembly.Instance(): imports argument is missing");
        var namespace = importObject[info[0]];
        if (namespace === undefined) throw new TypeError("WebAssembly.Instance(): import object field '" + info[0] + "' is not an object");
        var value = namespace[info[1]];
        var kind = info[2];
        if (kind === "function") {
          if (typeof value !== "function") throw new LinkError("import " + info[0] + "." + info[1] + " must be a function");
          var address = addressByWrapper.get(value);
          if (address === undefined) {
            var id = hosts.length;
            hosts.push({ fn: value, results: info[4] });
            address = N.hostFunction(id, info[3], info[4]);
          }
          externs.push([0, address]);
        } else if (kind === "memory") {
          if (!memoryAddress.has(value)) throw new LinkError("import " + info[0] + "." + info[1] + " must be a memory");
          externs.push([2, memoryAddress.get(value)]);
        } else if (kind === "table") {
          if (!tableAddress.has(value)) throw new LinkError("import " + info[0] + "." + info[1] + " must be a table");
          externs.push([1, tableAddress.get(value)]);
        } else {
          if (globalAddress.has(value)) externs.push([3, globalAddress.get(value)]);
          else if (typeof value === "number" || typeof value === "bigint") {
            var g = new Global({ value: "i32", mutable: false }, 0);
            externs.push([3, g._address]);
          } else throw new LinkError("import " + info[0] + "." + info[1] + " must be a global");
        }
      }
      var handle = N.instantiate(module._handle, externs);
      if (typeof handle === "string") fail(handle);
      var list = N.exports(handle);
      var exports = {};
      for (var j = 0; j < list.length; j++) {
        var entry = list[j];
        var value2;
        if (entry[1] === 0) value2 = wrapperFor(entry[2], entry[0]);
        else if (entry[1] === 1) value2 = tableFor(entry[2]);
        else if (entry[1] === 2) value2 = memoryFor(entry[2]);
        else value2 = globalFor(entry[2]);
        exports[entry[0]] = value2;
      }
      define(this, "exports", Object.freeze(exports));
    }
  }

  function instantiateModule(module, importObject) {
    return new Instance(module, importObject);
  }

  var WebAssembly = {};
  define(WebAssembly, "Module", Module);
  define(WebAssembly, "Instance", Instance);
  define(WebAssembly, "Memory", Memory);
  define(WebAssembly, "Table", Table);
  define(WebAssembly, "Global", Global);
  define(WebAssembly, "CompileError", CompileError);
  define(WebAssembly, "LinkError", LinkError);
  define(WebAssembly, "RuntimeError", RuntimeError);
  define(WebAssembly, "validate", function validate(bytes) {
    var handle = N.compile(bytesOf(bytes));
    return typeof handle !== "string";
  });
  define(WebAssembly, "compile", function compile(bytes) {
    return new Promise(function (resolve) { resolve(new Module(bytes)); });
  });
  define(WebAssembly, "instantiate", function instantiate(source, importObject) {
    return new Promise(function (resolve) {
      if (source instanceof Module) resolve(new Instance(source, importObject));
      else {
        var module = new Module(source);
        resolve({ module: module, instance: new Instance(module, importObject) });
      }
    });
  });
  define(WebAssembly, "compileStreaming", function compileStreaming(response) {
    return Promise.resolve(response).then(function (r) { return r.arrayBuffer(); }).then(function (bytes) { return new Module(bytes); });
  });
  define(WebAssembly, "instantiateStreaming", function instantiateStreaming(response, importObject) {
    return Promise.resolve(response).then(function (r) { return r.arrayBuffer(); }).then(function (bytes) {
      var module = new Module(bytes);
      return { module: module, instance: new Instance(module, importObject) };
    });
  });
  define(globalThis, "WebAssembly", WebAssembly);
  delete globalThis.liora_wasm;
})();
