// liora:self-hosted
// The `Array` statics and prototype methods step by step as the specification has them, through
// the property protocol of the receiver. `builtins/generic.rs` sends here what the native
// methods do not cover: an array with holes while a prototype has index keys, accessor or
// read-only elements, a changed species, and every receiver that is no plain array.
(function () {
  'use strict';
  // A page may replace these later.
  var Object = globalThis.Object, TypeError = globalThis.TypeError, RangeError = globalThis.RangeError;
  var shared = globalThis.liora_generic, generic = {};
  var call = Function.prototype.call.bind(Function.prototype.call);
  var construct = Reflect.construct, defineProperty = Object.defineProperty;
  var isArray = Array.isArray, NativeArray = Array, nativeSort = shared.nativeSort, nativeJoin = shared.nativeJoin, isForeignArray = shared.isForeignArray;
  var speciesSymbol = Symbol.species, spreadable = Symbol.isConcatSpreadable, iteratorSymbol = Symbol.iterator;
  var max = Math.max, min = Math.min, trunc = Math.trunc, MAX_LENGTH = Number.MAX_SAFE_INTEGER;

  function isObject(value) {
    return value !== null && (typeof value === 'object' || typeof value === 'function') || typeof value === 'undefined' && value !== undefined;
  }
  function isConstructor(value) {
    if (typeof value !== 'function') return false;
    try {
      construct(Object, [], value);
      return true;
    } catch (error) {
      return false;
    }
  }
  function toInteger(value) {
    value = +value;
    return value !== value ? 0 : trunc(value) + 0;
  }
  function toLength(value) {
    return min(max(toInteger(value), 0), MAX_LENGTH);
  }
  function relative(value, length) {
    var index = toInteger(value);
    return index < 0 ? max(length + index, 0) : min(index, length);
  }
  function put(target, key, value) {
    defineProperty(target, key, { value: value, writable: true, enumerable: true, configurable: true });
  }
  function toObject(value) {
    if (value === undefined || value === null) throw new TypeError('Array method called on null or undefined');
    return Object(value);
  }
  function lengthOf(object) {
    return toLength(object.length);
  }
  function callable(value) {
    if (typeof value !== 'function') throw new TypeError(`${typeof value === 'symbol' ? 'callback' : isObject(value) ? 'callback' : String(value)} is not a function`);
  }
  function arrayCreate(length) {
    if (length > 4294967295) throw new RangeError('Invalid array length');
    return new NativeArray(length);
  }
  function speciesCreate(original, length) {
    if (!isArray(original)) return arrayCreate(length);
    var constructor = original.constructor;
    if (isForeignArray(constructor)) constructor = undefined;
    if (isObject(constructor)) {
      constructor = constructor[speciesSymbol];
      if (constructor === null) constructor = undefined;
    }
    if (constructor === undefined) return arrayCreate(length);
    if (!isConstructor(constructor)) throw new TypeError('species is not a constructor');
    return new constructor(length);
  }
  function setLength(target, length) {
    target.length = length;
  }
  function tooLong(length) {
    if (length > MAX_LENGTH) throw new TypeError('Array is too long');
  }
  function move(target, from, to) {
    if (from in target) target[to] = target[from];
    else delete target[to];
  }

  generic.at = function (index) {
    var source = toObject(this), length = lengthOf(source);
    index = toInteger(index);
    if (index < 0) index += length;
    return index < 0 || index >= length ? undefined : source[index];
  };
  generic.concat = function (...items) {
    var source = toObject(this), out = speciesCreate(source, 0), count = 0;
    for (var at = -1; at < items.length; at++) {
      var item = at < 0 ? source : items[at];
      var spread = false;
      if (isObject(item)) {
        spread = item[spreadable];
        spread = spread === undefined ? isArray(item) : !!spread;
      }
      if (!spread) {
        tooLong(count + 1);
        put(out, count++, item);
        continue;
      }
      var length = lengthOf(item);
      tooLong(count + length);
      for (var i = 0; i < length; i++, count++) if (i in item) put(out, count, item[i]);
    }
    setLength(out, count);
    return out;
  };
  generic.copyWithin = function (to, start, end) {
    var target = toObject(this), length = lengthOf(target);
    to = relative(to, length);
    var from = relative(start, length), count = min((end === undefined ? length : relative(end, length)) - from, length - to);
    var step = from < to && to < from + count ? -1 : 1;
    if (step < 0) from += count - 1, to += count - 1;
    for (; count > 0; count--, from += step, to += step) move(target, from, to);
    return target;
  };
  generic.fill = function (value, start, end) {
    var target = toObject(this), length = lengthOf(target), i = relative(start, length);
    for (var to = end === undefined ? length : relative(end, length); i < to; i++) target[i] = value;
    return target;
  };
  generic.includes = function (wanted, start) {
    var source = toObject(this), length = lengthOf(source);
    if (length === 0) return false;
    var n = toInteger(start);
    if (n === Infinity) return false;
    for (var i = n >= 0 ? n : max(length + n, 0); i < length; i++) {
      var value = source[i];
      if (value === wanted || value !== value && wanted !== wanted) return true;
    }
    return false;
  };
  generic.indexOf = function (wanted, start) {
    var source = toObject(this), length = lengthOf(source);
    if (length === 0) return -1;
    var n = toInteger(start);
    if (n === Infinity) return -1;
    for (var i = n >= 0 ? n : max(length + n, 0); i < length; i++) if (i in source && source[i] === wanted) return i;
    return -1;
  };
  generic.lastIndexOf = function (wanted, start) {
    var source = toObject(this), length = lengthOf(source);
    if (length === 0) return -1;
    var n = arguments.length > 1 ? toInteger(start) : length - 1;
    if (n === -Infinity) return -1;
    for (var i = n >= 0 ? min(n, length - 1) : length + n; i >= 0; i--) if (i in source && source[i] === wanted) return i;
    return -1;
  };

  function visiting(name, run) {
    generic[name] = function (visit, thisArg) {
      var source = toObject(this), length = lengthOf(source);
      callable(visit);
      return run(source, length, visit, thisArg);
    };
  }
  visiting('forEach', function (source, length, visit, thisArg) {
    for (var i = 0; i < length; i++) if (i in source) call(visit, thisArg, source[i], i, source);
  });
  visiting('some', function (source, length, visit, thisArg) {
    for (var i = 0; i < length; i++) if (i in source && call(visit, thisArg, source[i], i, source)) return true;
    return false;
  });
  visiting('every', function (source, length, visit, thisArg) {
    for (var i = 0; i < length; i++) if (i in source && !call(visit, thisArg, source[i], i, source)) return false;
    return true;
  });
  visiting('map', function (source, length, visit, thisArg) {
    var out = speciesCreate(source, length);
    for (var i = 0; i < length; i++) if (i in source) put(out, i, call(visit, thisArg, source[i], i, source));
    return out;
  });
  visiting('filter', function (source, length, visit, thisArg) {
    var out = speciesCreate(source, 0), count = 0;
    for (var i = 0; i < length; i++) {
      if (!(i in source)) continue;
      var value = source[i];
      if (call(visit, thisArg, value, i, source)) put(out, count++, value);
    }
    return out;
  });
  function finder(name, last, wantsIndex) {
    visiting(name, function (source, length, visit, thisArg) {
      for (var n = 0; n < length; n++) {
        var i = last ? length - 1 - n : n, value = source[i];
        if (call(visit, thisArg, value, i, source)) return wantsIndex ? i : value;
      }
      return wantsIndex ? -1 : undefined;
    });
  }
  finder('find', false, false);
  finder('findIndex', false, true);
  finder('findLast', true, false);
  finder('findLastIndex', true, true);
  function reducer(name, last) {
    generic[name] = function (visit, first) {
      var source = toObject(this), length = lengthOf(source), n = 0, value = first, i;
      callable(visit);
      if (arguments.length < 2) {
        for (; n < length; n++) if ((i = last ? length - 1 - n : n) in source) break;
        if (n >= length) throw new TypeError('Reduce of empty array with no initial value');
        value = source[i];
        n++;
      }
      for (; n < length; n++) if ((i = last ? length - 1 - n : n) in source) value = call(visit, undefined, value, source[i], i, source);
      return value;
    };
  }
  reducer('reduce', false);
  reducer('reduceRight', true);

  function flatten(target, source, length, at, depth, mapper, thisArg) {
    for (var i = 0; i < length; i++) {
      if (!(i in source)) continue;
      var value = source[i];
      if (mapper) value = call(mapper, thisArg, value, i, source);
      if (depth > 0 && isArray(value)) at = flatten(target, value, lengthOf(value), at, depth - 1);
      else {
        tooLong(at + 1);
        put(target, at++, value);
      }
    }
    return at;
  }
  generic.flat = function (depth) {
    var source = toObject(this), length = lengthOf(source);
    depth = depth === undefined ? 1 : max(toInteger(depth), 0);
    var out = speciesCreate(source, 0);
    flatten(out, source, length, 0, depth);
    return out;
  };
  generic.flatMap = function (mapper, thisArg) {
    var source = toObject(this), length = lengthOf(source);
    callable(mapper);
    var out = speciesCreate(source, 0);
    flatten(out, source, length, 0, 1, mapper, thisArg);
    return out;
  };

  generic.pop = function () {
    var target = toObject(this), length = lengthOf(target);
    if (length === 0) return void setLength(target, 0);
    var value = target[length - 1];
    delete target[length - 1];
    setLength(target, length - 1);
    return value;
  };
  generic.push = function (...items) {
    var target = toObject(this), length = lengthOf(target);
    tooLong(length + items.length);
    for (var i = 0; i < items.length; i++) target[length++] = items[i];
    setLength(target, length);
    return length;
  };
  generic.shift = function () {
    var target = toObject(this), length = lengthOf(target);
    if (length === 0) return void setLength(target, 0);
    var value = target[0];
    for (var i = 1; i < length; i++) move(target, i, i - 1);
    delete target[length - 1];
    setLength(target, length - 1);
    return value;
  };
  generic.unshift = function (...items) {
    var target = toObject(this), length = lengthOf(target), added = items.length, i;
    if (added > 0) {
      tooLong(length + added);
      for (i = length; i > 0; i--) move(target, i - 1, i + added - 1);
      for (i = 0; i < added; i++) target[i] = items[i];
    }
    setLength(target, length + added);
    return length + added;
  };
  generic.reverse = function () {
    var target = toObject(this), length = lengthOf(target);
    for (var low = 0, high = length - 1; low < high; low++, high--) {
      var hasLow = low in target, first = hasLow ? target[low] : undefined;
      var hasHigh = high in target, last = hasHigh ? target[high] : undefined;
      if (hasLow && hasHigh) {
        target[low] = last;
        target[high] = first;
      } else if (hasHigh) {
        target[low] = last;
        delete target[high];
      } else if (hasLow) {
        delete target[low];
        target[high] = first;
      }
    }
    return target;
  };
  generic.slice = function (start, end) {
    var source = toObject(this), length = lengthOf(source), from = relative(start, length);
    var to = end === undefined ? length : relative(end, length), out = speciesCreate(source, max(to - from, 0)), count = 0;
    for (; from < to; from++, count++) if (from in source) put(out, count, source[from]);
    setLength(out, count);
    return out;
  };
  function removedCount(length, from, given, deleted) {
    if (given === 0) return 0;
    if (given === 1) return length - from;
    return min(max(toInteger(deleted), 0), length - from);
  }
  generic.splice = function (start, deleted, ...items) {
    var target = toObject(this), length = lengthOf(target), from = relative(start, length), added = items.length;
    var removed = removedCount(length, from, arguments.length, deleted), i;
    tooLong(length + added - removed);
    var out = speciesCreate(target, removed);
    for (i = 0; i < removed; i++) if (from + i in target) put(out, i, target[from + i]);
    setLength(out, removed);
    if (added < removed) {
      for (i = from; i < length - removed; i++) move(target, i + removed, i + added);
      for (i = length; i > length - removed + added; i--) delete target[i - 1];
    } else if (added > removed) {
      for (i = length - removed; i > from; i--) move(target, i + removed - 1, i + added - 1);
    }
    for (i = 0; i < added; i++) target[from + i] = items[i];
    setLength(target, length - removed + added);
    return out;
  };

  function compareWith(compare) {
    return function (a, b) {
      if (a === undefined) return b === undefined ? 0 : 1;
      if (b === undefined) return -1;
      if (compare !== undefined) {
        var order = +call(compare, undefined, a, b);
        return order !== order ? 0 : order;
      }
      var left = `${a}`, right = `${b}`;
      return left < right ? -1 : left > right ? 1 : 0;
    };
  }
  function sorted(values, compare) {
    return call(nativeSort, values, compareWith(compare));
  }
  generic.sort = function (compare) {
    if (compare !== undefined) callable(compare);
    var target = toObject(this), length = lengthOf(target), values = [], i;
    if (length <= 1) return target;
    for (i = 0; i < length; i++) if (i in target) put(values, values.length, target[i]);
    sorted(values, compare);
    for (i = 0; i < values.length; i++) target[i] = values[i];
    for (; i < length; i++) delete target[i];
    return target;
  };
  generic.toSorted = function (compare) {
    if (compare !== undefined) callable(compare);
    var source = toObject(this), length = lengthOf(source), values = [];
    var out = arrayCreate(length);
    for (var i = 0; i < length; i++) put(values, i, source[i]);
    sorted(values, compare);
    for (i = 0; i < length; i++) put(out, i, values[i]);
    return out;
  };
  generic.toReversed = function () {
    var source = toObject(this), length = lengthOf(source), out = arrayCreate(length);
    for (var i = 0; i < length; i++) put(out, i, source[length - i - 1]);
    return out;
  };
  generic.toSpliced = function (start, skip, ...items) {
    var source = toObject(this), length = lengthOf(source), from = relative(start, length), added = items.length;
    var skipped = removedCount(length, from, arguments.length, skip);
    var size = length + added - skipped;
    tooLong(size);
    var out = arrayCreate(size), i = 0, at = from + skipped;
    for (; i < from; i++) put(out, i, source[i]);
    for (var j = 0; j < added; j++, i++) put(out, i, items[j]);
    for (; i < size; i++, at++) put(out, i, source[at]);
    return out;
  };
  generic.with = function (index, value) {
    var source = toObject(this), length = lengthOf(source), at = toInteger(index);
    if (at < 0) at += length;
    if (at >= length || at < 0) throw new RangeError('Invalid index');
    var out = arrayCreate(length);
    for (var i = 0; i < length; i++) put(out, i, i === at ? value : source[i]);
    return out;
  };

  var joining = [];
  function joined(source, separator, each) {
    for (var at = 0; at < joining.length; at++) if (joining[at] === source) return '';
    put(joining, joining.length, source);
    try {
      var length = lengthOf(source), values = [];
      separator = separator === undefined ? ',' : `${separator}`;
      for (var i = 0; i < length; i++) put(values, i, each(source[i]));
      return call(nativeJoin, values, separator);
    } finally {
      joining.length--;
    }
  }
  generic.join = function (separator) {
    return joined(toObject(this), separator, function (item) { return item === undefined || item === null ? '' : `${item}`; });
  };
  generic.toLocaleString = function () {
    var locales = arguments[0], options = arguments[1];
    return joined(toObject(this), ',', function (item) { return item === undefined || item === null ? '' : `${item.toLocaleString(locales, options)}`; });
  };

  generic.from = function (items, mapper, thisArg) {
    var own = isConstructor(this);
    if (mapper !== undefined) callable(mapper);
    if (items === undefined || items === null) throw new TypeError(`${items} is not iterable`);
    var method = items[iteratorSymbol], index = 0, out;
    if (method !== undefined && method !== null) {
      if (typeof method !== 'function') throw new TypeError('Array.from: the iterator method is not a function');
      out = own ? new this() : [];
      for (var item of { [iteratorSymbol]: function () { return call(method, items); } }) {
        put(out, index, mapper === undefined ? item : call(mapper, thisArg, item, index));
        index++;
      }
    } else {
      var source = Object(items), length = lengthOf(source);
      out = own ? new this(length) : arrayCreate(length);
      for (; index < length; index++) put(out, index, mapper === undefined ? source[index] : call(mapper, thisArg, source[index], index));
    }
    setLength(out, index);
    return out;
  };
  generic.of = function (...items) {
    var length = items.length, out = isConstructor(this) ? new this(length) : arrayCreate(length);
    for (var i = 0; i < length; i++) put(out, i, items[i]);
    setLength(out, length);
    return out;
  };
  Object.keys(generic).forEach(function (name) { shared['Array.' + name] = generic[name]; });
})();
