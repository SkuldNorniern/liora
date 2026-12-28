// liora:self-hosted
// The typed array, ArrayBuffer, SharedArrayBuffer and DataView API, step by step as the
// specification has it, on the byte-level primitives of `builtins/typed_kernel.rs`.
(function () {
  'use strict';
  var t = globalThis.liora_typed;
  delete globalThis.liora_typed;
  var generic = globalThis.liora_generic;
  delete globalThis.liora_generic;
  var call = Function.prototype.call.bind(Function.prototype.call);
  var defineProperty = Object.defineProperty, getPrototypeOf = Object.getPrototypeOf, setPrototypeOf = Object.setPrototypeOf;
  var getDescriptor = Object.getOwnPropertyDescriptor, ownKeys = Reflect.ownKeys;
  var NativeProxy = Proxy, NativeBigInt = BigInt, reflectConstruct = Reflect.construct;
  var trunc = Math.trunc, min = Math.min, max = Math.max, floor = Math.floor;
  var speciesSymbol = Symbol.species, iteratorSymbol = Symbol.iterator, tagSymbol = Symbol.toStringTag;
  var toPrimitiveSymbol = Symbol.toPrimitive;
  var arraySort = Array.prototype.sort, arrayToString = Array.prototype.toString;
  var MAX_INDEX = 9007199254740991;

  var KINDS = ['Int8', 'Uint8', 'Uint8Clamped', 'Int16', 'Uint16', 'Int32', 'Uint32', 'Float32', 'Float64', 'BigInt64', 'BigUint64'];
  var SIZES = [1, 1, 1, 2, 2, 4, 4, 4, 8, 8, 8];
  var FIRST_BIGINT = 9;

  function isObject(value) {
    return value !== null && (typeof value === 'object' || typeof value === 'function');
  }
  function isCallable(value) {
    return typeof value === 'function';
  }
  var constructHandler = { construct: function () { return constructHandler; } };
  var TypedArray = getPrototypeOf(Int8Array);
  function isConstructor(value) {
    if (value === TypedArray) return true;
    if (typeof value !== 'function') return false;
    try {
      new (new NativeProxy(value, constructHandler))();
      return true;
    } catch (error) {
      return false;
    }
  }
  function toPrimitive(value, hint) {
    if (!isObject(value)) return value;
    var exotic = value[toPrimitiveSymbol];
    if (exotic !== undefined && exotic !== null) {
      if (!isCallable(exotic)) throw new TypeError('@@toPrimitive is not a function');
      var result = call(exotic, value, hint);
      if (isObject(result)) throw new TypeError('Cannot convert object to primitive value');
      return result;
    }
    var order = hint === 'string' ? ['toString', 'valueOf'] : ['valueOf', 'toString'];
    for (var i = 0; i < 2; i++) {
      var method = value[order[i]];
      if (isCallable(method)) {
        var primitive = call(method, value);
        if (!isObject(primitive)) return primitive;
      }
    }
    throw new TypeError('Cannot convert object to primitive value');
  }
  function toInteger(value) {
    var n = +value;
    return n !== n ? 0 : trunc(n) + 0;
  }
  function toIndex(value) {
    if (value === undefined) return 0;
    var n = toInteger(value);
    if (n < 0 || n > MAX_INDEX) throw new RangeError('Invalid index');
    return n;
  }
  function toObject(value) {
    if (value === undefined || value === null) throw new TypeError('Cannot convert undefined or null to object');
    return Object(value);
  }
  function toLength(value) {
    return min(max(toInteger(value), 0), MAX_INDEX);
  }
  function toBigInt(value) {
    var primitive = toPrimitive(value, 'number');
    switch (typeof primitive) {
      case 'bigint': return primitive;
      case 'boolean': return primitive ? 1n : 0n;
      case 'string': return NativeBigInt(primitive);
    }
    throw new TypeError('Cannot convert ' + String(typeof primitive) + ' to a BigInt');
  }
  function convert(kind, value) {
    return kind >= FIRST_BIGINT ? toBigInt(value) : +value;
  }
  function relative(value, length) {
    var n = toInteger(value);
    return n < 0 ? max(length + n, 0) : min(n, length);
  }
  function relativeEnd(value, length) {
    return value === undefined ? length : relative(value, length);
  }
  function speciesConstructor(object, fallback) {
    var constructor = object.constructor;
    if (constructor === undefined) return fallback;
    if (!isObject(constructor)) throw new TypeError('constructor is not an object');
    var species = constructor[speciesSymbol];
    if (species === fallback) return species;
    if (species === undefined || species === null) return fallback;
    if (!isConstructor(species)) throw new TypeError('species is not a constructor');
    return species;
  }
  function prototypeOf(newTarget, fallback) {
    var proto = newTarget.prototype;
    return isObject(proto) ? proto : fallback;
  }
  function method(object, key) {
    var found = object[key];
    if (found === undefined || found === null) return undefined;
    if (!isCallable(found)) throw new TypeError(String(key) + ' is not a function');
    return found;
  }
  function describe(target, name, fn) {
    defineProperty(fn, 'name', { value: name, configurable: true });
    return fn;
  }
  function define(target, key, value) {
    defineProperty(target, key, { value: value, writable: true, enumerable: false, configurable: true });
  }
  function getter(target, key, name, fn, setter) {
    describe(target, 'get ' + name, fn);
    defineProperty(target, key, { get: fn, set: setter, enumerable: false, configurable: true });
  }
  function frozen(target, key, value) {
    defineProperty(target, key, { value: value, writable: false, enumerable: false, configurable: false });
  }

  // Buffers
  function isBuffer(value, shared) {
    return isObject(value) && t.bufKind(value) === (shared ? 1 : 0);
  }
  function detached(buffer) { return (t.bufState(buffer) & 1) !== 0; }
  function resizable(buffer) { return (t.bufState(buffer) & 2) !== 0; }
  function immutable(buffer) { return (t.bufState(buffer) & 4) !== 0; }

  var ArrayBufferPrototype = ArrayBuffer.prototype;
  var DataViewPrototype = DataView.prototype;
  var nativeIsView = ArrayBuffer.isView;
  var dataViewAccess = {};
  KINDS.concat(['Float16']).forEach(function (name) {
    if (name === 'Uint8Clamped') return;
    dataViewAccess[name] = [DataViewPrototype['get' + name], DataViewPrototype['set' + name]];
  });

  function ArrayBufferConstructor(length) {
    if (new.target === undefined) throw new TypeError('Constructor ArrayBuffer requires new');
    var byteLength = toIndex(length), options = arguments[1], maxLength = -1;
    if (isObject(options)) {
      var requested = options.maxByteLength;
      if (requested !== undefined) maxLength = toIndex(requested);
    }
    if (maxLength >= 0 && byteLength > maxLength) throw new RangeError('Invalid array buffer max length');
    var proto = prototypeOf(new.target, ArrayBufferPrototype);
    return t.bufNew(false, byteLength, maxLength, proto);
  }
  function SharedArrayBufferConstructor(length) {
    if (new.target === undefined) throw new TypeError('Constructor SharedArrayBuffer requires new');
    var byteLength = toIndex(length), options = arguments[1], maxLength = -1;
    if (isObject(options)) {
      var requested = options.maxByteLength;
      if (requested !== undefined) maxLength = toIndex(requested);
    }
    if (maxLength >= 0 && byteLength > maxLength) throw new RangeError('Invalid array buffer max length');
    var proto = prototypeOf(new.target, SharedArrayBufferPrototype);
    return t.bufNew(true, byteLength, maxLength, proto);
  }
  var SharedArrayBufferPrototype = {};
  var ArrayBufferCtor = describe(null, 'ArrayBuffer', ArrayBufferConstructor);
  var SharedArrayBufferCtor = describe(null, 'SharedArrayBuffer', SharedArrayBufferConstructor);
  [[ArrayBufferCtor, ArrayBufferPrototype], [SharedArrayBufferCtor, SharedArrayBufferPrototype]].forEach(function (pair) {
    frozen(pair[0], 'prototype', pair[1]);
    define(pair[1], 'constructor', pair[0]);
    define(globalThis, pair[0].name, pair[0]);
  });
  var speciesGetter = getDescriptor({ get [speciesSymbol]() { return this; } }, speciesSymbol).get;
  [ArrayBufferCtor, SharedArrayBufferCtor].forEach(function (ctor) {
    getter(ctor, speciesSymbol, '[Symbol.species]', speciesGetter);
  });
  define(ArrayBufferCtor, 'isView', describe(null, 'isView', { isView(arg) { return isObject(arg) && (t.taKind(arg) >= 0 || t.dvLength(arg) !== -2); } }.isView));

  function thisBuffer(value, shared, name) {
    if (!isBuffer(value, shared)) throw new TypeError(name + ' called on an incompatible receiver');
    return value;
  }
  var bufferMethods = {
    slice(start, end) {
      var O = thisBuffer(this, false, 'ArrayBuffer.prototype.slice');
      if (detached(O)) throw new TypeError('ArrayBuffer is detached');
      var length = t.bufLength(O);
      var first = relative(start, length), final = relativeEnd(end, length);
      var newLength = max(final - first, 0);
      var made = new (speciesConstructor(O, ArrayBufferCtor))(newLength);
      if (!isBuffer(made, false)) throw new TypeError('species constructor did not return an ArrayBuffer');
      if (detached(made)) throw new TypeError('species constructor returned a detached ArrayBuffer');
      if (immutable(made)) throw new TypeError('species constructor returned an immutable ArrayBuffer');
      if (made === O) throw new TypeError('species constructor returned the same ArrayBuffer');
      if (t.bufLength(made) < newLength) throw new TypeError('species constructor returned a too small ArrayBuffer');
      if (detached(O)) throw new TypeError('ArrayBuffer is detached');
      var current = t.bufLength(O);
      if (first < current) t.bufCopy(O, first, made, 0, min(newLength, current - first));
      return made;
    },
    resize(newLength) {
      var O = this;
      if (!isBuffer(O, false) || !resizable(O)) throw new TypeError('ArrayBuffer.prototype.resize called on a non-resizable buffer');
      var length = toIndex(newLength);
      if (detached(O)) throw new TypeError('ArrayBuffer is detached');
      if (length > t.bufMax(O)) throw new RangeError('Invalid array buffer length');
      t.bufResize(O, length);
    },
    transfer() { return copyAndDetach(this, arguments[0], true, false, 'transfer'); },
    transferToFixedLength() { return copyAndDetach(this, arguments[0], false, false, 'transferToFixedLength'); },
    transferToImmutable() { return copyAndDetach(this, arguments[0], false, true, 'transferToImmutable'); },
    sliceToImmutable(start, end) {
      var O = thisBuffer(this, false, 'ArrayBuffer.prototype.sliceToImmutable');
      if (detached(O)) throw new TypeError('ArrayBuffer is detached');
      var length = t.bufLength(O);
      var first = relative(start, length), final = relativeEnd(end, length);
      var newLength = max(final - first, 0);
      if (detached(O)) throw new TypeError('ArrayBuffer is detached');
      var current = t.bufLength(O);
      if (first + newLength > current) throw new RangeError('Invalid array buffer length');
      var made = t.bufNew(false, newLength, -1);
      t.bufCopy(O, first, made, 0, newLength);
      t.bufFreeze(made);
      return made;
    }
  };
  function copyAndDetach(O, newLength, keepResizable, makeImmutable, name) {
    if (!isBuffer(O, false)) throw new TypeError('ArrayBuffer.prototype.' + name + ' called on an incompatible receiver');
    var length = newLength === undefined ? t.bufLength(O) : toIndex(newLength);
    if (detached(O)) throw new TypeError('ArrayBuffer is detached');
    if (immutable(O)) throw new TypeError('ArrayBuffer is immutable');
    var maxLength = keepResizable && resizable(O) ? t.bufMax(O) : -1;
    if (maxLength >= 0 && length > maxLength) throw new RangeError('Invalid array buffer length');
    return t.bufTransfer(O, length, keepResizable, makeImmutable);
  }
  ['slice', 'resize', 'transfer', 'transferToFixedLength', 'transferToImmutable', 'sliceToImmutable'].forEach(function (name) {
    define(ArrayBufferPrototype, name, bufferMethods[name]);
  });
  var bufferGetters = {
    get byteLength() { return t.bufLength(thisBuffer(this, false, 'get ArrayBuffer.prototype.byteLength')); },
    get maxByteLength() {
      var O = thisBuffer(this, false, 'get ArrayBuffer.prototype.maxByteLength');
      if (detached(O)) return 0;
      return resizable(O) ? t.bufMax(O) : t.bufLength(O);
    },
    get resizable() { return resizable(thisBuffer(this, false, 'get ArrayBuffer.prototype.resizable')); },
    get detached() { return detached(thisBuffer(this, false, 'get ArrayBuffer.prototype.detached')); },
    get immutable() { return immutable(thisBuffer(this, false, 'get ArrayBuffer.prototype.immutable')); }
  };
  ['immutable'].forEach(function (name) {
    getter(ArrayBufferPrototype, name, name, getDescriptor(bufferGetters, name).get);
  });
  defineProperty(ArrayBufferPrototype, tagSymbol, { value: 'ArrayBuffer', configurable: true });

  var sharedMethods = {
    slice(start, end) {
      var O = thisBuffer(this, true, 'SharedArrayBuffer.prototype.slice');
      var length = t.bufLength(O);
      var first = relative(start, length), final = relativeEnd(end, length);
      var newLength = max(final - first, 0);
      var made = new (speciesConstructor(O, SharedArrayBufferCtor))(newLength);
      if (!isBuffer(made, true)) throw new TypeError('species constructor did not return a SharedArrayBuffer');
      if (made === O) throw new TypeError('species constructor returned the same SharedArrayBuffer');
      if (t.bufLength(made) < newLength) throw new TypeError('species constructor returned a too small SharedArrayBuffer');
      t.bufCopy(O, first, made, 0, newLength);
      return made;
    },
    grow(newLength) {
      var O = this;
      if (!isBuffer(O, true) || t.bufMax(O) < 0) throw new TypeError('SharedArrayBuffer.prototype.grow called on a non-growable buffer');
      var length = toIndex(newLength);
      if (length > t.bufMax(O) || length < t.bufLength(O)) throw new RangeError('Invalid array buffer length');
      t.bufResize(O, length);
    }
  };
  define(SharedArrayBufferPrototype, 'slice', sharedMethods.slice);
  define(SharedArrayBufferPrototype, 'grow', sharedMethods.grow);
  var sharedGetters = {
    get byteLength() { return t.bufLength(thisBuffer(this, true, 'get SharedArrayBuffer.prototype.byteLength')); },
    get growable() { return t.bufMax(thisBuffer(this, true, 'get SharedArrayBuffer.prototype.growable')) >= 0; },
    get maxByteLength() {
      var O = thisBuffer(this, true, 'get SharedArrayBuffer.prototype.maxByteLength');
      return t.bufMax(O) >= 0 ? t.bufMax(O) : t.bufLength(O);
    }
  };
  ['byteLength', 'growable', 'maxByteLength'].forEach(function (name) {
    getter(SharedArrayBufferPrototype, name, name, getDescriptor(sharedGetters, name).get);
  });
  defineProperty(SharedArrayBufferPrototype, tagSymbol, { value: 'SharedArrayBuffer', configurable: true });

  // Typed arrays
  getter(TypedArray, speciesSymbol, '[Symbol.species]', speciesGetter);
  var TypedArrayPrototype = TypedArray.prototype;
  var intrinsicPrototypes = [], intrinsicConstructors = [];
  KINDS.forEach(function (name, kind) {
    intrinsicPrototypes[kind] = globalThis[name + 'Array'].prototype;
  });

  function validate(O) {
    var length = t.taLength(O);
    if (length < 0) {
      throw new TypeError(t.taKind(O) < 0 ? 'this is not a typed array' : 'typed array is detached or out of bounds');
    }
    return length;
  }
  function validateWritable(O) {
    var length = validate(O);
    if (immutable(t.taBuffer(O))) throw new TypeError('typed array buffer is immutable');
    return length;
  }
  function isBigIntArray(O) { return t.taKind(O) >= FIRST_BIGINT; }
  function createFromConstructor(C, args) {
    var made = reflectConstruct(C, args);
    var length = validate(made);
    if (args.length === 1 && typeof args[0] === 'number' && length < args[0]) throw new TypeError('typed array is too short');
    return made;
  }
  function createFromConstructorN(C, count) {
    var made = new C(count);
    var length = validate(made);
    if (length < count) throw new TypeError('typed array is too short');
    return made;
  }
  var plainSpecies = false;
  function speciesCreate(exemplar, args, writable) {
    return createWith(exemplar, speciesConstructor(exemplar, intrinsicConstructors[t.taKind(exemplar)]), args, writable);
  }
  function createWith(exemplar, C, args, writable) {
    plainSpecies = false;
    var kind = t.taKind(exemplar);
    if (C === intrinsicConstructors[kind] && args.length === 1 && typeof args[0] === 'number') {
      plainSpecies = true;
      return t.taNew(kind, undefined, 0, args[0], intrinsicPrototypes[kind]);
    }
    var made = createFromConstructor(C, args);
    if (isBigIntArray(made) !== isBigIntArray(exemplar)) throw new TypeError('species constructor returned a typed array of another content type');
    if (writable && immutable(t.taBuffer(made))) throw new TypeError('species constructor returned a typed array over an immutable buffer');
    return made;
  }
  function createSameType(exemplar, length) {
    return t.taNew(t.taKind(exemplar), undefined, 0, length, intrinsicPrototypes[t.taKind(exemplar)]);
  }
  function store(O, index, value) {
    O[index] = convert(t.taKind(O), value);
  }
  function callbackFor(value) {
    if (!isCallable(value)) throw new TypeError('callback is not a function');
    return value;
  }
  function sameValueZero(a, b) {
    return a === b || (a !== a && b !== b);
  }

  var proto = {
    at(index) {
      var length = validate(this), n = toInteger(index);
      var k = n >= 0 ? n : length + n;
      if (k < 0 || k >= length) return undefined;
      return this[k];
    },
    copyWithin(target, start) {
      var length = validateWritable(this), end = arguments[2];
      var to = relative(target, length), from = relative(start, length), final = relativeEnd(end, length);
      var count = min(final - from, length - to);
      if (count > 0) {
        var current = validate(this);
        count = min(count, current - from, current - to);
        if (count > 0) t.taCopy(this, from, this, to, count);
      }
      return this;
    },
    every(callbackfn) {
      var length = validate(this), thisArg = arguments[1];
      callbackFor(callbackfn);
      for (var k = 0; k < length; k++) {
        if (!(thisArg === undefined ? callbackfn(this[k], k, this) : call(callbackfn, thisArg, this[k], k, this))) return false;
      }
      return true;
    },
    fill(value) {
      var length = validateWritable(this);
      var kind = t.taKind(this);
      value = convert(kind, value);
      var start = relative(arguments[1], length), end = relativeEnd(arguments[2], length);
      length = validate(this);
      end = min(end, length);
      t.taFill(this, value, start, end);
      return this;
    },
    filter(callbackfn) {
      validate(this);
      var thisArg = arguments[1];
      callbackFor(callbackfn);
      var kept = t.taFilter(this, callbackfn, thisArg);
      var kind = t.taKind(this), C = speciesConstructor(this, intrinsicConstructors[kind]);
      var captured = t.taKind(kept) >= 0 ? t.taLength(kept) : kept.length;
      if (C === intrinsicConstructors[kind] && t.taKind(kept) >= 0) return kept;
      var made = createWith(this, C, [captured], true);
      for (var n = 0; n < captured; n++) store(made, n, kept[n]);
      return made;
    },
    find(predicate) {
      var length = validate(this), thisArg = arguments[1];
      callbackFor(predicate);
      for (var k = 0; k < length; k++) {
        var value = this[k];
        if ((thisArg === undefined ? predicate(value, k, this) : call(predicate, thisArg, value, k, this))) return value;
      }
      return undefined;
    },
    findIndex(predicate) {
      var length = validate(this), thisArg = arguments[1];
      callbackFor(predicate);
      for (var k = 0; k < length; k++) {
        if ((thisArg === undefined ? predicate(this[k], k, this) : call(predicate, thisArg, this[k], k, this))) return k;
      }
      return -1;
    },
    findLast(predicate) {
      var length = validate(this), thisArg = arguments[1];
      callbackFor(predicate);
      for (var k = length - 1; k >= 0; k--) {
        var value = this[k];
        if ((thisArg === undefined ? predicate(value, k, this) : call(predicate, thisArg, value, k, this))) return value;
      }
      return undefined;
    },
    findLastIndex(predicate) {
      var length = validate(this), thisArg = arguments[1];
      callbackFor(predicate);
      for (var k = length - 1; k >= 0; k--) {
        if ((thisArg === undefined ? predicate(this[k], k, this) : call(predicate, thisArg, this[k], k, this))) return k;
      }
      return -1;
    },
    forEach(callbackfn) {
      var length = validate(this), thisArg = arguments[1];
      callbackFor(callbackfn);
      if (thisArg === undefined) {
        for (var k = 0; k < length; k++) callbackfn(this[k], k, this);
      } else {
        for (var j = 0; j < length; j++) call(callbackfn, thisArg, this[j], j, this);
      }
    },
    includes(searchElement) {
      var length = validate(this);
      if (length === 0) return false;
      var n = toInteger(arguments[1]);
      if (n === Infinity) return false;
      var k = n >= 0 ? n : max(length + n, 0);
      var current = max(t.taLength(this), 0);
      if (searchElement === undefined) return k < length && max(k, current) < length;
      return t.taSearch(this, searchElement, k, min(length, current), 1) >= 0;
    },
    indexOf(searchElement) {
      var length = validate(this);
      if (length === 0) return -1;
      var n = toInteger(arguments[1]);
      if (n === Infinity) return -1;
      var k = n >= 0 ? n : max(length + n, 0);
      if (searchElement === undefined) return -1;
      return t.taSearch(this, searchElement, k, min(length, max(t.taLength(this), 0)), 0);
    },
    join(separator) {
      var length = validate(this);
      var sep = separator === undefined ? ',' : `${separator}`;
      return t.taJoin(this, sep, length);
    },
    lastIndexOf(searchElement) {
      var length = validate(this);
      if (length === 0) return -1;
      var n = arguments.length > 1 ? toInteger(arguments[1]) : length - 1;
      if (n === -Infinity) return -1;
      var k = n >= 0 ? min(n, length - 1) : length + n;
      if (searchElement === undefined) return -1;
      k = min(k, max(t.taLength(this), 0) - 1);
      return k < 0 ? -1 : t.taSearch(this, searchElement, k, 0, 2);
    },
    map(callbackfn) {
      var length = validate(this), thisArg = arguments[1];
      callbackFor(callbackfn);
      var kind = t.taKind(this), C = speciesConstructor(this, intrinsicConstructors[kind]);
      var made, start = 0;
      if (C === intrinsicConstructors[kind]) {
        var done = t.taMap(this, callbackfn, thisArg, intrinsicPrototypes[kind]);
        if (t.taKind(done) >= 0) return done;
        made = t.taNew(kind, undefined, 0, length, intrinsicPrototypes[kind]);
        var big = kind >= FIRST_BIGINT;
        for (; start < done.length; start++) made[start] = big ? toBigInt(done[start]) : +done[start];
      } else {
        made = createWith(this, C, [length], true);
      }
      return mapFrom(this, callbackfn, thisArg, made, start, length);
    },
    reduce(callbackfn) {
      var length = validate(this), k = 0, accumulator;
      callbackFor(callbackfn);
      if (length === 0 && arguments.length < 2) throw new TypeError('Reduce of empty array with no initial value');
      if (arguments.length >= 2) accumulator = arguments[1];
      else accumulator = this[k++];
      for (; k < length; k++) accumulator = callbackfn(accumulator, this[k], k, this);
      return accumulator;
    },
    reduceRight(callbackfn) {
      var length = validate(this), k = length - 1, accumulator;
      callbackFor(callbackfn);
      if (length === 0 && arguments.length < 2) throw new TypeError('Reduce of empty array with no initial value');
      if (arguments.length >= 2) accumulator = arguments[1];
      else accumulator = this[k--];
      for (; k >= 0; k--) accumulator = callbackfn(accumulator, this[k], k, this);
      return accumulator;
    },
    reverse() {
      var length = validateWritable(this);
      t.taReverse(this);
      return this;
    },
    set(source) {
      var target = this, offset = arguments[1];
      if (t.taKind(target) < 0) throw new TypeError('this is not a typed array');
      if (immutable(t.taBuffer(target))) throw new TypeError('typed array buffer is immutable');
      var targetOffset = toInteger(offset);
      if (targetOffset < 0) throw new RangeError('offset is out of bounds');
      var targetLength = t.taLength(target);
      if (isObject(source) && t.taKind(source) >= 0) {
        if (targetLength < 0) throw new TypeError('typed array is detached or out of bounds');
        var sourceLength = t.taLength(source);
        if (sourceLength < 0) throw new TypeError('typed array is detached or out of bounds');
        if (isBigIntArray(target) !== isBigIntArray(source)) throw new TypeError('Cannot mix BigInt and other types');
        if (targetOffset === Infinity || sourceLength + targetOffset > targetLength) throw new RangeError('offset is out of bounds');
        if (immutable(t.taBuffer(target))) throw new TypeError('typed array buffer is immutable');
        t.taCopy(source, 0, target, targetOffset, sourceLength);
        return;
      }
      if (targetLength < 0) throw new TypeError('typed array is detached or out of bounds');
      var src = toObject(source), length = toLength(src.length);
      if (targetOffset === Infinity || length + targetOffset > targetLength) throw new RangeError('offset is out of bounds');
      if (immutable(t.taBuffer(target))) throw new TypeError('typed array buffer is immutable');
      var kind = t.taKind(target);
      for (var k = 0; k < length; k++) target[targetOffset + k] = convert(kind, src[k]);
    },
    slice(start, end) {
      var length = validate(this);
      var k = relative(start, length), final = relativeEnd(end, length);
      var count = max(final - k, 0);
      var made = speciesCreate(this, [count], true);
      if (count > 0) {
        length = validate(this);
        final = min(final, length);
        count = max(final - k, 0);
        if (t.taKind(made) === t.taKind(this)) {
          t.taCopy(this, k, made, 0, count, true);
        } else {
          for (var n = 0; k < final; k++, n++) store(made, n, this[k]);
        }
      }
      return made;
    },
    some(callbackfn) {
      var length = validate(this), thisArg = arguments[1];
      callbackFor(callbackfn);
      for (var k = 0; k < length; k++) {
        if ((thisArg === undefined ? callbackfn(this[k], k, this) : call(callbackfn, thisArg, this[k], k, this))) return true;
      }
      return false;
    },
    sort(comparefn) {
      if (comparefn !== undefined && !isCallable(comparefn)) throw new TypeError('The comparison function must be either a function or undefined');
      var length = validateWritable(this);
      if (comparefn === undefined) {
        t.taSort(this, length);
        return this;
      }
      t.taSortBy(this, comparefn);
      return this;
    },
    subarray(start, end) {
      var O = this, kind = t.taKind(O);
      if (kind < 0) throw new TypeError('this is not a typed array');
      var buffer = t.taBuffer(O);
      var current = t.taLength(O), sourceLength = current < 0 ? 0 : current;
      var beginIndex = relative(start, sourceLength);
      var beginByteOffset = t.taOffset(O) + beginIndex * SIZES[kind];
      if (t.taTracking(O) && end === undefined) return speciesCreate(O, [buffer, beginByteOffset]);
      var endIndex = relativeEnd(end, sourceLength);
      return speciesCreate(O, [buffer, beginByteOffset, max(endIndex - beginIndex, 0)]);
    },
    toLocaleString() {
      var length = validate(this), out = '';
      for (var k = 0; k < length; k++) {
        if (k > 0) out += ',';
        var element = this[k];
        if (element !== undefined && element !== null) out += String(element.toLocaleString());
      }
      return out;
    },
    toReversed() {
      var length = validate(this);
      var made = createSameType(this, length);
      if (t.taLength(this) === length) {
        t.taCopy(this, 0, made, 0, length, false);
        t.taReverse(made);
        return made;
      }
      for (var k = 0; k < length; k++) made[k] = this[length - k - 1];
      return made;
    },
    toSorted(comparefn) {
      if (comparefn !== undefined && !isCallable(comparefn)) throw new TypeError('The comparison function must be either a function or undefined');
      var length = validate(this);
      var made = createSameType(this, length);
      if (comparefn === undefined) {
        t.taCopy(this, 0, made, 0, length, false);
        t.taSort(made, length);
        return made;
      }
      t.taCopy(this, 0, made, 0, length, false);
      t.taSortBy(made, comparefn);
      return made;
    },
    with(index, value) {
      var length = validate(this), relativeIndex = toInteger(index);
      var actual = relativeIndex >= 0 ? relativeIndex : length + relativeIndex;
      var kind = t.taKind(this);
      var numeric = convert(kind, value);
      var current = t.taLength(this);
      if (!(actual >= 0 && actual < current)) throw new RangeError('Invalid typed array index');
      var made = createSameType(this, length);
      if (current === length) {
        t.taCopy(this, 0, made, 0, length, false);
        made[actual] = numeric;
        return made;
      }
      for (var k = 0; k < length; k++) store(made, k, k === actual ? numeric : this[k]);
      return made;
    }
  };
  function mapFrom(O, callbackfn, thisArg, made, start, length) {
    var big = t.taKind(made) >= FIRST_BIGINT;
    for (var k = start; k < length; k++) {
      var result = call(callbackfn, thisArg, O[k], k, O);
      made[k] = big ? toBigInt(result) : +result;
    }
    return made;
  }
  function sortedValues(O, length, comparefn) {
    var values = [];
    for (var k = 0; k < length; k++) values[k] = O[k];
    if (comparefn === undefined) {
      return call(arraySort, values, defaultCompare);
    }
    return call(arraySort, values, function (x, y) {
      var order = +comparefn(x, y);
      return order !== order ? 0 : order;
    });
  }
  function defaultCompare(x, y) {
    if (x !== x) return y !== y ? 0 : 1;
    if (y !== y) return -1;
    if (x < y) return -1;
    if (x > y) return 1;
    if (x === 0 && y === 0) {
      var a = 1 / x === -Infinity, b = 1 / y === -Infinity;
      return a === b ? 0 : a ? -1 : 1;
    }
    return 0;
  }
  generic.subarray = proto.subarray;
  generic.at = proto.at;
  generic.speciesGetter = speciesGetter;
  ownKeys(proto).forEach(function (key) {
    if (key !== 'subarray' && key !== 'at') define(TypedArrayPrototype, key, proto[key]);
  });
  define(TypedArrayPrototype, 'toString', arrayToString);

  var protoGetters = {
    get buffer() {
      if (t.taKind(this) < 0) throw new TypeError('this is not a typed array');
      return t.taBuffer(this);
    },
    get byteLength() {
      var kind = t.taKind(this);
      if (kind < 0) throw new TypeError('this is not a typed array');
      return max(t.taLength(this), 0) * SIZES[kind];
    },
    get byteOffset() {
      if (t.taKind(this) < 0) throw new TypeError('this is not a typed array');
      return t.taLength(this) < 0 ? 0 : t.taOffset(this);
    },
    get length() {
      if (t.taKind(this) < 0) throw new TypeError('this is not a typed array');
      return max(t.taLength(this), 0);
    }
  };

  // Constructors
  function allocate(kind, newTarget, length) {
    return t.taNew(kind, undefined, 0, length, prototypeOf(newTarget, intrinsicPrototypes[kind]));
  }
  function fromList(O, kind, list) {
    for (var k = 0; k < list.length; k++) O[k] = convert(kind, list[k]);
    return O;
  }
  function iteratorToList(items, usingIterator) {
    var iterator = call(usingIterator, items);
    if (!isObject(iterator)) throw new TypeError('Result of the Symbol.iterator method is not an object');
    var next = iterator.next, list = [], n = 0;
    for (;;) {
      var step = call(next, iterator);
      if (!isObject(step)) throw new TypeError('Iterator result is not an object');
      if (step.done) return list;
      list[n++] = step.value;
    }
  }
  function construct(kind, newTarget, args) {
    var first = args[0];
    if (!isObject(first)) {
      var length = toIndex(first);
      return allocate(kind, newTarget, length);
    }
    var O;
    var proto = prototypeOf(newTarget, intrinsicPrototypes[kind]);
    if (t.taKind(first) >= 0) {
      var sourceLength = t.taLength(first);
      if (sourceLength < 0) throw new TypeError('typed array is detached or out of bounds');
      if ((t.taKind(first) >= FIRST_BIGINT) !== (kind >= FIRST_BIGINT)) throw new TypeError('Cannot mix BigInt and other types');
      O = t.taNew(kind, undefined, 0, sourceLength, proto);
      t.taCopy(first, 0, O, 0, sourceLength);
      return O;
    }
    if (t.bufKind(first) >= 0) {
      var size = SIZES[kind], offset = toIndex(args[1]);
      if (offset % size !== 0) throw new RangeError('start offset should be a multiple of ' + size);
      var newLength = args[2] === undefined ? undefined : toIndex(args[2]);
      if (detached(first)) throw new TypeError('buffer is detached');
      var bufferLength = t.bufLength(first), fixed = t.bufMax(first) < 0;
      if (newLength === undefined && !fixed) {
        if (offset > bufferLength) throw new RangeError('Start offset is outside the bounds of the buffer');
        return t.taNew(kind, first, offset, -1, proto);
      }
      var byteLength;
      if (newLength === undefined) {
        if (bufferLength % size !== 0) throw new RangeError('byte length should be a multiple of ' + size);
        byteLength = bufferLength - offset;
        if (byteLength < 0) throw new RangeError('Start offset is outside the bounds of the buffer');
        newLength = byteLength / size;
      } else {
        byteLength = newLength * size;
        if (offset + byteLength > bufferLength) throw new RangeError('Invalid typed array length');
      }
      return t.taNew(kind, first, offset, newLength, proto);
    }
    var usingIterator = method(first, iteratorSymbol);
    if (usingIterator !== undefined) {
      var list = iteratorToList(first, usingIterator);
      return fromList(t.taNew(kind, undefined, 0, list.length, proto), kind, list);
    }
    var count = toLength(first.length);
    O = t.taNew(kind, undefined, 0, count, proto);
    for (var k = 0; k < count; k++) O[k] = convert(kind, first[k]);
    return O;
  }
  function makeConstructor(kind) {
    var C = function (length, byteOffset, byteLength) {
      if (new.target === undefined) throw new TypeError('Constructor ' + KINDS[kind] + 'Array requires new');
      return construct(kind, new.target, arguments);
    };
    describe(null, KINDS[kind] + 'Array', C);
    setPrototypeOf(C, TypedArray);
    var P = intrinsicPrototypes[kind];
    frozen(C, 'prototype', P);
    define(P, 'constructor', C);
    frozen(C, 'BYTES_PER_ELEMENT', SIZES[kind]);
    frozen(P, 'BYTES_PER_ELEMENT', SIZES[kind]);
    define(globalThis, KINDS[kind] + 'Array', C);
    intrinsicConstructors[kind] = C;
    generic[KINDS[kind] + 'Array'] = C;
  }
  KINDS.forEach(function (name, kind) { makeConstructor(kind); });

  var statics = {
    from(source) {
      var C = this, mapfn = arguments[1], thisArg = arguments[2];
      if (!isConstructor(C)) throw new TypeError('%TypedArray%.from: this is not a constructor');
      var mapping = mapfn !== undefined;
      if (mapping && !isCallable(mapfn)) throw new TypeError('%TypedArray%.from: mapper is not a function');
      var usingIterator = method(source, iteratorSymbol), values, length, target;
      if (usingIterator !== undefined) {
        values = iteratorToList(source, usingIterator);
        length = values.length;
        target = createFromConstructorN(C, length);
      } else {
        values = toObject(source);
        length = toLength(values.length);
        target = createFromConstructorN(C, length);
      }
      for (var k = 0; k < length; k++) {
        var value = values[k];
        if (mapping) value = call(mapfn, thisArg, value, k);
        target[k] = convert(t.taKind(target), value);
      }
      return target;
    },
    of() {
      var C = this, length = arguments.length;
      if (!isConstructor(C)) throw new TypeError('%TypedArray%.of: this is not a constructor');
      var target = createFromConstructorN(C, length);
      for (var k = 0; k < length; k++) target[k] = convert(t.taKind(target), arguments[k]);
      return target;
    }
  };
  define(TypedArray, 'from', statics.from);
  define(TypedArray, 'of', statics.of);

  // Uint8Array base64 and hex
  var BASE64 = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/';
  var BASE64URL = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_';
  var HEX = '0123456789abcdef';
  var UINT8 = 1;
  function validateUint8Array(O) {
    if (t.taKind(O) !== UINT8) throw new TypeError('this is not a Uint8Array');
  }
  function optionsObject(options) {
    if (options === undefined) return {};
    if (!isObject(options)) throw new TypeError('options must be an object');
    return options;
  }
  function alphabetOf(options) {
    var alphabet = options.alphabet;
    if (alphabet === undefined) return BASE64;
    if (alphabet === 'base64') return BASE64;
    if (alphabet === 'base64url') return BASE64URL;
    throw new TypeError('alphabet must be "base64" or "base64url"');
  }
  function lastChunkOf(options) {
    var handling = options.lastChunkHandling;
    if (handling === undefined) return 'loose';
    if (handling === 'loose' || handling === 'strict' || handling === 'stop-before-partial') return handling;
    throw new TypeError('invalid lastChunkHandling');
  }
  function isSpace(c) {
    return c === ' ' || c === '\t' || c === '\n' || c === '\f' || c === '\r';
  }
  function skipSpace(text, index) {
    while (index < text.length && isSpace(text[index])) index++;
    return index;
  }
  function decodeChunk(chunk, strict, bytes) {
    var n = chunk.length, v = [];
    for (var i = 0; i < n; i++) v[i] = chunk[i];
    if (n === 2) {
      if (strict && (v[1] & 15) !== 0) return false;
      bytes[bytes.length] = (v[0] << 2) | (v[1] >> 4);
    } else if (n === 3) {
      if (strict && (v[2] & 3) !== 0) return false;
      bytes[bytes.length] = (v[0] << 2) | (v[1] >> 4);
      bytes[bytes.length] = ((v[1] & 15) << 4) | (v[2] >> 2);
    } else {
      bytes[bytes.length] = (v[0] << 2) | (v[1] >> 4);
      bytes[bytes.length] = ((v[1] & 15) << 4) | (v[2] >> 2);
      bytes[bytes.length] = ((v[2] & 3) << 6) | v[3];
    }
    return true;
  }
  function fromBase64(text, alphabet, handling, maxLength) {
    var bytes = [], chunk = [], read = 0, index = 0, length = text.length;
    if (maxLength === 0) return { read: 0, bytes: bytes, error: false };
    for (;;) {
      index = skipSpace(text, index);
      if (index === length) {
        if (chunk.length > 0) {
          if (handling === 'stop-before-partial') return { read: read, bytes: bytes, error: false };
          if (handling === 'loose') {
            if (chunk.length === 1) return { read: read, bytes: bytes, error: true };
            decodeChunk(chunk, false, bytes);
          } else {
            return { read: read, bytes: bytes, error: true };
          }
        }
        return { read: length, bytes: bytes, error: false };
      }
      var c = text[index];
      index++;
      if (c === '=') {
        if (chunk.length < 2) return { read: read, bytes: bytes, error: true };
        index = skipSpace(text, index);
        if (chunk.length === 2) {
          if (index === length) {
            if (handling === 'stop-before-partial') return { read: read, bytes: bytes, error: false };
            return { read: read, bytes: bytes, error: true };
          }
          if (text[index] === '=') index = skipSpace(text, index + 1);
        }
        if (index < length) return { read: read, bytes: bytes, error: true };
        if (!decodeChunk(chunk, handling === 'strict', bytes)) return { read: read, bytes: bytes, error: true };
        return { read: length, bytes: bytes, error: false };
      }
      var value = call(stringIndexOf, alphabet, c);
      if (c.length !== 1 || value < 0) return { read: read, bytes: bytes, error: true };
      var remaining = maxLength - bytes.length;
      if ((remaining === 1 && chunk.length === 2) || (remaining === 2 && chunk.length === 3)) {
        return { read: read, bytes: bytes, error: false };
      }
      chunk[chunk.length] = value;
      if (chunk.length === 4) {
        decodeChunk(chunk, false, bytes);
        chunk = [];
        read = index;
        if (bytes.length === maxLength) return { read: read, bytes: bytes, error: false };
      }
    }
  }
  function fromHex(text, maxLength) {
    var bytes = [], read = 0, length = text.length;
    if (length % 2 !== 0) return { read: 0, bytes: bytes, error: true };
    while (read < length && bytes.length < maxLength) {
      var high = call(stringIndexOf, HEX, call(toLower, text[read])), low = call(stringIndexOf, HEX, call(toLower, text[read + 1]));
      if (high < 0 || low < 0) return { read: read, bytes: bytes, error: true };
      read += 2;
      bytes[bytes.length] = high * 16 + low;
    }
    return { read: read, bytes: bytes, error: false };
  }
  var stringIndexOf = String.prototype.indexOf, toLower = String.prototype.toLowerCase;
  function requireString(value) {
    if (typeof value !== 'string') throw new TypeError('argument must be a string');
  }
  function fromBytes(bytes) {
    var made = t.taNew(UINT8, undefined, 0, bytes.length, intrinsicPrototypes[UINT8]);
    for (var i = 0; i < bytes.length; i++) made[i] = bytes[i];
    return made;
  }
  function writeInto(O, result) {
    for (var i = 0; i < result.bytes.length; i++) O[i] = result.bytes[i];
    if (result.error) throw new SyntaxError('invalid input');
    return { read: result.read, written: result.bytes.length };
  }
  var uint8Statics = {
    fromBase64(string) {
      requireString(string);
      var options = optionsObject(arguments[1]);
      var alphabet = alphabetOf(options), handling = lastChunkOf(options);
      var result = fromBase64(string, alphabet, handling, MAX_INDEX);
      if (result.error) throw new SyntaxError('invalid base64 input');
      return fromBytes(result.bytes);
    },
    fromHex(string) {
      requireString(string);
      var result = fromHex(string, MAX_INDEX);
      if (result.error) throw new SyntaxError('invalid hex input');
      return fromBytes(result.bytes);
    }
  };
  var uint8Methods = {
    setFromBase64(string) {
      validateUint8Array(this);
      if (immutable(t.taBuffer(this))) throw new TypeError('typed array buffer is immutable');
      requireString(string);
      var options = optionsObject(arguments[1]);
      var alphabet = alphabetOf(options), handling = lastChunkOf(options);
      var length = validateWritable(this);
      return writeInto(this, fromBase64(string, alphabet, handling, length));
    },
    setFromHex(string) {
      validateUint8Array(this);
      if (immutable(t.taBuffer(this))) throw new TypeError('typed array buffer is immutable');
      requireString(string);
      var length = validateWritable(this);
      return writeInto(this, fromHex(string, length));
    },
    toBase64() {
      validateUint8Array(this);
      var options = optionsObject(arguments[0]);
      var alphabet = alphabetOf(options), omitPadding = !!options.omitPadding;
      var length = validate(this), out = '';
      for (var i = 0; i < length; i += 3) {
        var a = this[i], b = i + 1 < length ? this[i + 1] : 0, c = i + 2 < length ? this[i + 2] : 0;
        var triple = (a << 16) | (b << 8) | c;
        out += alphabet[triple >> 18] + alphabet[(triple >> 12) & 63];
        if (i + 1 < length) out += alphabet[(triple >> 6) & 63]; else if (!omitPadding) out += '=';
        if (i + 2 < length) out += alphabet[triple & 63]; else if (!omitPadding) out += '=';
      }
      return out;
    },
    toHex() {
      validateUint8Array(this);
      var length = validate(this), out = '';
      for (var i = 0; i < length; i++) out += HEX[this[i] >> 4] + HEX[this[i] & 15];
      return out;
    }
  };
  ownKeys(uint8Statics).forEach(function (key) { define(intrinsicConstructors[UINT8], key, uint8Statics[key]); });
  ownKeys(uint8Methods).forEach(function (key) { define(intrinsicPrototypes[UINT8], key, uint8Methods[key]); });

  // Atomics, for the one thread there is
  function integerArray(O, waitable) {
    var length = validate(O), kind = t.taKind(O);
    if (waitable ? kind !== 5 && kind !== 9 : kind === 7 || kind === 8 || kind === 2) throw new TypeError('invalid typed array type for Atomics');
    return length;
  }
  function atomicIndex(O, length, requestIndex) {
    var index = toIndex(requestIndex);
    if (index >= length) throw new RangeError('Invalid atomic access index');
    return index;
  }
  function recheck(O, index) {
    var length = t.taLength(O);
    if (length < 0) throw new TypeError('typed array is detached or out of bounds');
    if (index >= length) throw new RangeError('Invalid atomic access index');
  }
  function atomicValue(kind, value) {
    return kind >= FIRST_BIGINT ? toBigInt(value) : toInteger(value);
  }
  function wrapped(O, value) {
    var scratch = t.taNew(t.taKind(O), undefined, 0, 1, undefined);
    scratch[0] = value;
    return scratch[0];
  }
  function readModifyWrite(operation) {
    return function (typedArray, index, value) {
      var length = integerArray(typedArray, false);
      if (immutable(t.taBuffer(typedArray))) throw new TypeError('typed array buffer is immutable');
      var i = atomicIndex(typedArray, length, index);
      var v = atomicValue(t.taKind(typedArray), value);
      recheck(typedArray, i);
      var old = typedArray[i];
      typedArray[i] = operation(old, v);
      return old;
    };
  }
  var atomicOperations = {
    add: function (a, b) { return a + b; },
    and: function (a, b) { return a & b; },
    exchange: function (a, b) { return b; },
    or: function (a, b) { return a | b; },
    sub: function (a, b) { return a - b; },
    xor: function (a, b) { return a ^ b; }
  };
  var atomicsMethods = {
    compareExchange(typedArray, index, expectedValue, replacementValue) {
      var length = integerArray(typedArray, false);
      if (immutable(t.taBuffer(typedArray))) throw new TypeError('typed array buffer is immutable');
      var i = atomicIndex(typedArray, length, index), kind = t.taKind(typedArray);
      var expected = atomicValue(kind, expectedValue), replacement = atomicValue(kind, replacementValue);
      recheck(typedArray, i);
      if (immutable(t.taBuffer(typedArray))) throw new TypeError('typed array buffer is immutable');
      var old = typedArray[i];
      if (old === wrapped(typedArray, expected)) typedArray[i] = replacement;
      return old;
    },
    isLockFree(size) {
      var n = toInteger(size);
      return n === 1 || n === 2 || n === 4 || n === 8;
    },
    load(typedArray, index) {
      var length = integerArray(typedArray, false);
      var i = atomicIndex(typedArray, length, index);
      recheck(typedArray, i);
      return typedArray[i];
    },
    store(typedArray, index, value) {
      var length = integerArray(typedArray, false);
      if (immutable(t.taBuffer(typedArray))) throw new TypeError('typed array buffer is immutable');
      var i = atomicIndex(typedArray, length, index);
      var v = atomicValue(t.taKind(typedArray), value);
      recheck(typedArray, i);
      typedArray[i] = v;
      return v;
    },
    notify(typedArray, index, count) {
      var length = integerArray(typedArray, true);
      atomicIndex(typedArray, length, index);
      if (count !== undefined) max(toInteger(count), 0);
      return 0;
    },
    wait(typedArray, index, value, timeout) {
      var length = integerArray(typedArray, true);
      if (t.bufKind(t.taBuffer(typedArray)) !== 1) throw new TypeError('Atomics.wait requires a shared typed array');
      var i = atomicIndex(typedArray, length, index);
      var v = atomicValue(t.taKind(typedArray), value);
      var q = +timeout;
      recheck(typedArray, i);
      return typedArray[i] !== wrapped(typedArray, v) ? 'not-equal' : 'timed-out';
    },
    pause() {
      var n = arguments[0];
      if (n !== undefined && (typeof n !== 'number' || n !== n || trunc(n) !== n || n === Infinity || n === -Infinity)) throw new TypeError('Atomics.pause takes an integral number');
    }
  };
  var AtomicsObject = Atomics;
  ownKeys(atomicOperations).forEach(function (name) {
    var fn = readModifyWrite(atomicOperations[name]);
    var named = { [name](typedArray, index, value) { return fn(typedArray, index, value); } }[name];
    define(AtomicsObject, name, named);
  });
  ownKeys(atomicsMethods).forEach(function (name) { define(AtomicsObject, name, atomicsMethods[name]); });
  defineProperty(AtomicsObject, tagSymbol, { value: 'Atomics', configurable: true });
  define(globalThis, 'Atomics', AtomicsObject);

  // DataView
  function DataViewConstructor(buffer, byteOffset, byteLength) {
    if (new.target === undefined) throw new TypeError('Constructor DataView requires new');
    if (!isObject(buffer) || t.bufKind(buffer) < 0) throw new TypeError('First argument to DataView constructor must be an ArrayBuffer');
    var offset = toIndex(byteOffset);
    if (detached(buffer)) throw new TypeError('buffer is detached');
    var bufferLength = t.bufLength(buffer);
    if (offset > bufferLength) throw new RangeError('Start offset is outside the bounds of the buffer');
    var fixed = t.bufMax(buffer) < 0, viewLength = -1;
    if (byteLength === undefined) {
      if (fixed) viewLength = bufferLength - offset;
    } else {
      viewLength = toIndex(byteLength);
      if (offset + viewLength > bufferLength) throw new RangeError('Invalid DataView length');
    }
    var proto = prototypeOf(new.target, DataViewPrototype);
    if (detached(buffer)) throw new TypeError('buffer is detached');
    bufferLength = t.bufLength(buffer);
    if (offset > bufferLength) throw new RangeError('Start offset is outside the bounds of the buffer');
    if (byteLength !== undefined && offset + viewLength > bufferLength) throw new RangeError('Invalid DataView length');
    return t.dvNew(buffer, offset, viewLength, proto);
  }
  var DataViewCtor = describe(null, 'DataView', DataViewConstructor);
  frozen(DataViewCtor, 'prototype', DataViewPrototype);
  define(DataViewPrototype, 'constructor', DataViewCtor);
  define(globalThis, 'DataView', DataViewCtor);
  function thisView(O, name) {
    if (!isObject(O) || t.dvLength(O) === -2) throw new TypeError('DataView.prototype.' + name + ' called on an incompatible receiver');
    return O;
  }
  var viewGetters = {
    get buffer() { return t.dvBuffer(thisView(this, 'buffer')); },
    get byteLength() {
      var length = t.dvLength(thisView(this, 'byteLength'));
      if (length < 0) throw new TypeError('DataView is detached or out of bounds');
      return length;
    },
    get byteOffset() {
      var O = thisView(this, 'byteOffset');
      if (t.dvLength(O) < 0) throw new TypeError('DataView is detached or out of bounds');
      return t.dvOffset(O);
    }
  };
  function viewAccess(name, size, big) {
    var natives = dataViewAccess[name];
    var reader = natives[0], writer = natives[1];
    var access = {
      get(byteOffset) {
        var O = thisView(this, 'get' + name);
        var index = toIndex(byteOffset), little = !!arguments[1];
        var length = t.dvLength(O);
        if (length < 0) throw new TypeError('DataView is detached or out of bounds');
        if (index + size > length) throw new RangeError('Offset is outside the bounds of the DataView');
        return call(reader, O, index, little);
      },
      set(byteOffset, value) {
        var O = thisView(this, 'set' + name);
        var index = toIndex(byteOffset);
        var number = big ? toBigInt(value) : +value;
        var little = !!arguments[2];
        var length = t.dvLength(O);
        if (length < 0) throw new TypeError('DataView is detached or out of bounds');
        if (index + size > length) throw new RangeError('Offset is outside the bounds of the DataView');
        call(writer, O, index, number, little);
      }
    };
    generic['get' + name] = access.get;
    generic['set' + name] = access.set;
  }
  [['Int8', 1], ['Uint8', 1], ['Int16', 2], ['Uint16', 2], ['Int32', 4], ['Uint32', 4], ['Float16', 2], ['Float32', 4], ['Float64', 8]].forEach(function (entry) {
    viewAccess(entry[0], entry[1], false);
  });
  viewAccess('BigInt64', 8, true);
  viewAccess('BigUint64', 8, true);
})();
