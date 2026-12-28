// liora:self-hosted
// Spec-exact versions of builtins, for receivers the native ones do not cover: a RegExp with
// its own `exec` or flags, an array or promise whose `constructor` is not the default, and the
// statics of Array and Promise called on a subclass. `builtins/generic.rs` decides which runs.
(function () {
  'use strict';
  var generic = globalThis.liora_generic;
  var performThen = generic.performThen, isPromise = generic.isPromise;
  var call = Function.prototype.call.bind(Function.prototype.call);
  var construct = Reflect.construct, defineProperty = Object.defineProperty, create = Object.create;
  var getPrototypeOf = Object.getPrototypeOf, isArray = Array.isArray, is = Object.is;
  var slice = String.prototype.slice, indexOf = String.prototype.indexOf, codeAt = String.prototype.codePointAt;
  var charCodeAt = String.prototype.charCodeAt;
  var nativeParse = JSON.parse, objectKeys = Object.keys, reflectDefine = Reflect.defineProperty, reflectDelete = Reflect.deleteProperty, wrapperKind = generic.wrapperKind;
  var NativeRegExp = RegExp, NativePromise = Promise, NativeArray = Array;
  var iteratorSymbol = Symbol.iterator, speciesSymbol = Symbol.species, spreadable = Symbol.isConcatSpreadable;
  var matchIteratorPrototype = getPrototypeOf(''.matchAll(/a/g));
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
    return value !== value ? 0 : trunc(value);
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
  function speciesConstructor(object, fallback) {
    var found = object.constructor;
    if (found === undefined) return fallback;
    if (!isObject(found)) throw new TypeError('constructor is not an object');
    found = found[speciesSymbol];
    if (found === undefined || found === null) return fallback;
    if (!isConstructor(found)) throw new TypeError('species is not a constructor');
    return found;
  }

  // RegExp
  function receiver(value, name) {
    if (!isObject(value)) throw new TypeError('RegExp.prototype.' + name + ' called on a non-object');
    return value;
  }
  function run(regexp, text) {
    var exec = regexp.exec;
    if (typeof exec === 'function') {
      var result = call(exec, regexp, text);
      if (result !== null && !isObject(result)) throw new TypeError('exec returned a primitive');
      return result;
    }
    return call(generic.exec, regexp, text);
  }
  function advance(text, index, unicode) {
    if (!unicode || index + 1 >= text.length) return index + 1;
    return index + (call(codeAt, text, index) > 0xffff ? 2 : 1);
  }
  function has(text, part) {
    return call(indexOf, text, part) !== -1;
  }
  function isUnicode(flags) {
    return has(flags, 'u') || has(flags, 'v');
  }
  function substitute(matched, text, position, captures, groups, template) {
    var out = '', at = 0, count = captures.length;
    for (;;) {
      var dollar = call(indexOf, template, '$', at);
      if (dollar === -1 || dollar + 1 >= template.length) return out + call(slice, template, at);
      out += call(slice, template, at, dollar);
      var next = template[dollar + 1], code = call(charCodeAt, next, 0) - 48;
      at = dollar + 2;
      if (next === '$') out += '$';
      else if (next === '&') out += matched;
      else if (next === '`') out += call(slice, text, 0, position);
      else if (next === "'") out += call(slice, text, min(position + matched.length, text.length));
      else if (code >= 0 && code <= 9) {
        var second = at < template.length ? call(charCodeAt, template, at) - 48 : -1;
        var index = code;
        if (second >= 0 && second <= 9 && code * 10 + second >= 1 && code * 10 + second <= count) {
          index = code * 10 + second;
          at++;
        }
        if (index >= 1 && index <= count) {
          if (captures[index - 1] !== undefined) out += captures[index - 1];
        } else out += '$' + next;
      } else if (next === '<' && groups !== undefined) {
        var end = call(indexOf, template, '>', at);
        if (end === -1) out += '$<';
        else {
          var value = groups[call(slice, template, at, end)];
          if (value !== undefined) out += `${value}`;
          at = end + 1;
        }
      } else out += '$' + next;
    }
  }
  generic.symbol_replace = function (string, replacement) {
    var regexp = receiver(this, '[Symbol.replace]'), text = `${string}`;
    var callable = typeof replacement === 'function';
    if (!callable) replacement = `${replacement}`;
    var flags = `${regexp.flags}`, global = has(flags, 'g'), unicode = isUnicode(flags);
    if (global) regexp.lastIndex = 0;
    var results = [], count = 0, result;
    while ((result = run(regexp, text)) !== null) {
      put(results, count++, result);
      if (!global) break;
      if (`${result[0]}` === '') regexp.lastIndex = advance(text, toLength(regexp.lastIndex), unicode);
    }
    var out = '', next = 0;
    for (var i = 0; i < count; i++) {
      result = results[i];
      var length = max(toLength(result.length) - 1, 0), matched = `${result[0]}`;
      var position = max(min(toInteger(result.index), text.length), 0), captures = [];
      for (var n = 1; n <= length; n++) {
        var capture = result[n];
        put(captures, n - 1, capture === undefined ? capture : `${capture}`);
      }
      var groups = result.groups, piece;
      if (callable) {
        piece = `${groups === undefined
          ? replacement(matched, ...captures, position, text)
          : replacement(matched, ...captures, position, text, groups)}`;
      } else {
        if (groups !== undefined) groups = Object(groups);
        piece = substitute(matched, text, position, captures, groups, replacement);
      }
      if (position >= next) {
        out += call(slice, text, next, position) + piece;
        next = position + matched.length;
      }
    }
    return next >= text.length ? out : out + call(slice, text, next);
  };
  generic.symbol_match = function (string) {
    var regexp = receiver(this, '[Symbol.match]'), text = `${string}`, flags = `${regexp.flags}`;
    if (!has(flags, 'g')) return run(regexp, text);
    var unicode = isUnicode(flags), found = [], count = 0, result;
    regexp.lastIndex = 0;
    while ((result = run(regexp, text)) !== null) {
      var matched = `${result[0]}`;
      put(found, count++, matched);
      if (matched === '') regexp.lastIndex = advance(text, toLength(regexp.lastIndex), unicode);
    }
    return count === 0 ? null : found;
  };
  generic.symbol_matchAll = function (string) {
    var regexp = receiver(this, '[Symbol.matchAll]'), text = `${string}`;
    var constructor = speciesConstructor(regexp, NativeRegExp), flags = `${regexp.flags}`;
    var matcher = new constructor(regexp, flags), global = has(flags, 'g'), unicode = isUnicode(flags), done = false;
    matcher.lastIndex = toLength(regexp.lastIndex);
    var iterator = create(matchIteratorPrototype);
    defineProperty(iterator, 'next', {
      writable: true, enumerable: false, configurable: true,
      value: function next() {
        var result = done ? null : run(matcher, text);
        if (result === null) {
          done = true;
          return { value: undefined, done: true };
        }
        if (!global) done = true;
        else if (`${result[0]}` === '') matcher.lastIndex = advance(text, toLength(matcher.lastIndex), unicode);
        return { value: result, done: false };
      }
    });
    return iterator;
  };
  generic.matchNext = function (matcher, text, global, unicode) {
    var result = run(matcher, text);
    if (result === null) return { value: undefined, done: true };
    if (global && `${result[0]}` === '') matcher.lastIndex = advance(text, toLength(matcher.lastIndex), unicode);
    return { value: result, done: false };
  };
  generic.symbol_search = function (string) {
    var regexp = receiver(this, '[Symbol.search]'), text = `${string}`, before = regexp.lastIndex;
    if (!is(before, 0)) regexp.lastIndex = 0;
    var result = run(regexp, text);
    if (!is(regexp.lastIndex, before)) regexp.lastIndex = before;
    return result === null ? -1 : result.index;
  };
  generic.symbol_split = function (string, limit) {
    var regexp = receiver(this, '[Symbol.split]'), text = `${string}`;
    var constructor = speciesConstructor(regexp, NativeRegExp), flags = `${regexp.flags}`, unicode = isUnicode(flags);
    var splitter = new constructor(regexp, has(flags, 'y') ? flags : flags + 'y');
    var parts = [], count = 0, size = text.length;
    limit = limit === undefined ? 4294967295 : limit >>> 0;
    if (limit === 0) return parts;
    if (size === 0) {
      if (run(splitter, text) === null) put(parts, 0, text);
      return parts;
    }
    for (var from = 0, at = 0; at < size;) {
      splitter.lastIndex = at;
      var result = run(splitter, text), end;
      if (result === null || (end = min(toLength(splitter.lastIndex), size)) === from) {
        at = advance(text, at, unicode);
        continue;
      }
      put(parts, count++, call(slice, text, from, at));
      if (count === limit) return parts;
      from = at = end;
      var captures = max(toLength(result.length) - 1, 0);
      for (var i = 1; i <= captures; i++) {
        put(parts, count++, result[i]);
        if (count === limit) return parts;
      }
    }
    put(parts, count, call(slice, text, from));
    return parts;
  };
  generic.test = function (string) {
    return run(receiver(this, 'test'), `${string}`) !== null;
  };
  generic.toString = function () {
    receiver(this, 'toString');
    return `/${this.source}/${this.flags}`;
  };
  generic.get_flags = function () {
    var regexp = receiver(this, 'flags');
    return (regexp.hasIndices ? 'd' : '') + (regexp.global ? 'g' : '') + (regexp.ignoreCase ? 'i' : '')
      + (regexp.multiline ? 'm' : '') + (regexp.dotAll ? 's' : '') + (regexp.unicode ? 'u' : '')
      + (regexp.unicodeSets ? 'v' : '') + (regexp.sticky ? 'y' : '');
  };

  // String
  generic.raw = function (template) {
    var cooked = objectOf(template), raw = objectOf(cooked.raw), count = toLength(raw.length);
    if (count <= 0) return '';
    var out = '', i = 0;
    for (;;) {
      out += `${raw[i]}`;
      if (i + 1 === count) return out;
      if (i + 1 < arguments.length) out += `${arguments[i + 1]}`;
      i++;
    }
  };

  // Array
  function objectOf(value) {
    if (value === undefined || value === null) throw new TypeError('Array method called on null or undefined');
    return Object(value);
  }
  function arrayLike(source, length) {
    if (isArray(source)) {
      var constructor = source.constructor;
      if (isObject(constructor)) {
        constructor = constructor[speciesSymbol];
        if (constructor === null) constructor = undefined;
      }
      if (constructor !== undefined) {
        if (!isConstructor(constructor)) throw new TypeError('species is not a constructor');
        return new constructor(length);
      }
    }
    if (length > 4294967295) throw new RangeError('Invalid array length');
    return new NativeArray(length);
  }
  function callback(value) {
    if (typeof value !== 'function') throw new TypeError(typeof value === 'symbol' ? 'callback is not a function' : `${isObject(value) ? 'callback' : value} is not a function`);
  }
  generic.map = function (mapper, thisArg) {
    var source = objectOf(this), length = toLength(source.length);
    callback(mapper);
    var out = arrayLike(source, length);
    for (var i = 0; i < length; i++) if (i in source) put(out, i, call(mapper, thisArg, source[i], i, source));
    return out;
  };
  generic.filter = function (keep, thisArg) {
    var source = objectOf(this), length = toLength(source.length);
    callback(keep);
    var out = arrayLike(source, 0), count = 0;
    for (var i = 0; i < length; i++) {
      if (!(i in source)) continue;
      var value = source[i];
      if (call(keep, thisArg, value, i, source)) put(out, count++, value);
    }
    return out;
  };
  generic.slice = function (start, end) {
    var source = objectOf(this), length = toLength(source.length), from = relative(start, length);
    var to = end === undefined ? length : relative(end, length), out = arrayLike(source, max(to - from, 0)), count = 0;
    for (; from < to; from++, count++) if (from in source) put(out, count, source[from]);
    out.length = count;
    return out;
  };
  generic.splice = function (start, deleted, ...items) {
    var target = objectOf(this), length = toLength(target.length), from = relative(start, length), added = items.length;
    var removed = arguments.length === 0 ? 0 : arguments.length === 1 ? length - from : min(max(toInteger(deleted), 0), length - from);
    if (length + added - removed > MAX_LENGTH) throw new TypeError('Array is too long');
    var out = arrayLike(target, removed), i;
    for (i = 0; i < removed; i++) if (from + i in target) put(out, i, target[from + i]);
    out.length = removed;
    if (added < removed) {
      for (i = from; i < length - removed; i++) move(target, i + removed, i + added);
      for (i = length; i > length - removed + added; i--) delete target[i - 1];
    } else if (added > removed) {
      for (i = length - removed; i > from; i--) move(target, i + removed - 1, i + added - 1);
    }
    for (i = 0; i < added; i++) target[from + i] = items[i];
    target.length = length - removed + added;
    return out;
  };
  function move(target, from, to) {
    if (from in target) target[to] = target[from];
    else delete target[to];
  }
  generic.concat = function (...items) {
    var source = objectOf(this), out = arrayLike(source, 0), count = 0;
    for (var at = -1; at < items.length; at++) {
      var item = at < 0 ? source : items[at];
      var spread = false;
      if (isObject(item)) {
        spread = item[spreadable];
        spread = spread === undefined ? isArray(item) : !!spread;
      }
      if (!spread) {
        put(out, count++, item);
        continue;
      }
      var length = toLength(item.length);
      if (count + length > MAX_LENGTH) throw new TypeError('Array is too long');
      for (var i = 0; i < length; i++, count++) if (i in item) put(out, count, item[i]);
    }
    out.length = count;
    return out;
  };
  function flatten(target, source, length, at, depth, mapper, thisArg) {
    for (var i = 0; i < length; i++) {
      if (!(i in source)) continue;
      var value = source[i];
      if (mapper) value = call(mapper, thisArg, value, i, source);
      if (depth > 0 && isArray(value)) at = flatten(target, value, toLength(value.length), at, depth - 1);
      else put(target, at++, value);
    }
    return at;
  }
  generic.flat = function (depth) {
    var source = objectOf(this), length = toLength(source.length);
    depth = depth === undefined ? 1 : max(toInteger(depth), 0);
    var out = arrayLike(source, 0);
    flatten(out, source, length, 0, depth);
    return out;
  };
  generic.flatMap = function (mapper, thisArg) {
    var source = objectOf(this), length = toLength(source.length);
    callback(mapper);
    var out = arrayLike(source, 0);
    flatten(out, source, length, 0, 1, mapper, thisArg);
    return out;
  };
  generic.from = function (items, mapper, thisArg) {
    var own = isConstructor(this);
    if (mapper !== undefined) callback(mapper);
    var method = items[iteratorSymbol], index = 0, out;
    if (method !== undefined && method !== null) {
      if (typeof method !== 'function') throw new TypeError('Array.from: the iterator method is not a function');
      out = own ? new this() : [];
      for (var item of { [iteratorSymbol]: function () { return call(method, items); } }) {
        put(out, index, mapper === undefined ? item : call(mapper, thisArg, item, index));
        index++;
      }
    } else {
      var source = Object(items), length = toLength(source.length);
      out = own ? new this(length) : new NativeArray(length);
      for (; index < length; index++) put(out, index, mapper === undefined ? source[index] : call(mapper, thisArg, source[index], index));
    }
    out.length = index;
    return out;
  };
  generic.of = function (...items) {
    var length = items.length, out = isConstructor(this) ? new this(length) : new NativeArray(length);
    for (var i = 0; i < length; i++) put(out, i, items[i]);
    out.length = length;
    return out;
  };

  // Array methods on a proxy or another object that is no array: every access goes through
  // its traps and accessors.
  function each(name, run) {
    generic[name] = function (visit, thisArg) {
      var source = objectOf(this), length = toLength(source.length);
      callback(visit);
      return run(source, length, function (value, index) { return call(visit, thisArg, value, index, source); });
    };
  }
  each('forEach', function (source, length, visit) {
    for (var i = 0; i < length; i++) if (i in source) visit(source[i], i);
  });
  each('some', function (source, length, visit) {
    for (var i = 0; i < length; i++) if (i in source && visit(source[i], i)) return true;
    return false;
  });
  each('every', function (source, length, visit) {
    for (var i = 0; i < length; i++) if (i in source && !visit(source[i], i)) return false;
    return true;
  });
  function finder(name, last, wantsIndex) {
    each(name, function (source, length, visit) {
      for (var n = 0; n < length; n++) {
        var i = last ? length - 1 - n : n, value = source[i];
        if (visit(value, i)) return wantsIndex ? i : value;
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
      var source = objectOf(this), length = toLength(source.length), n = 0, value = first, i;
      callback(visit);
      if (arguments.length < 2) {
        for (; n < length; n++) if ((i = last ? length - 1 - n : n) in source) break;
        if (n >= length) throw new TypeError('Reduce of empty array with no initial value');
        value = source[i];
        n++;
      }
      for (; n < length; n++) if ((i = last ? length - 1 - n : n) in source) value = visit(value, source[i], i, source);
      return value;
    };
  }
  reducer('reduce', false);
  reducer('reduceRight', true);
  function setLength(target, length) {
    target.length = length;
    return length;
  }
  generic.push = function (...items) {
    var target = objectOf(this), length = toLength(target.length);
    if (length + items.length > MAX_LENGTH) throw new TypeError('Array is too long');
    for (var i = 0; i < items.length; i++) target[length++] = items[i];
    return setLength(target, length);
  };
  generic.pop = function () {
    var target = objectOf(this), length = toLength(target.length);
    if (length === 0) return void setLength(target, 0);
    var value = target[length - 1];
    delete target[length - 1];
    setLength(target, length - 1);
    return value;
  };
  generic.shift = function () {
    var target = objectOf(this), length = toLength(target.length);
    if (length === 0) return void setLength(target, 0);
    var value = target[0];
    for (var i = 1; i < length; i++) move(target, i, i - 1);
    delete target[length - 1];
    setLength(target, length - 1);
    return value;
  };
  generic.unshift = function (...items) {
    var target = objectOf(this), length = toLength(target.length), added = items.length, i;
    if (length + added > MAX_LENGTH) throw new TypeError('Array is too long');
    if (added > 0) {
      for (i = length; i > 0; i--) move(target, i - 1, i + added - 1);
      for (i = 0; i < added; i++) target[i] = items[i];
    }
    return setLength(target, length + added);
  };
  generic.reverse = function () {
    var target = objectOf(this), length = toLength(target.length);
    for (var low = 0, high = length - 1; low < high; low++, high--) {
      var hasLow = low in target, first = hasLow ? target[low] : undefined;
      var hasHigh = high in target, last = hasHigh ? target[high] : undefined;
      if (hasHigh) target[low] = last;
      else if (hasLow) delete target[low];
      if (hasLow) target[high] = first;
      else if (hasHigh) delete target[high];
    }
    return target;
  };
  generic.fill = function (value, start, end) {
    var target = objectOf(this), length = toLength(target.length), i = relative(start, length);
    for (var to = end === undefined ? length : relative(end, length); i < to; i++) target[i] = value;
    return target;
  };
  generic.copyWithin = function (to, start, end) {
    var target = objectOf(this), length = toLength(target.length);
    to = relative(to, length);
    var from = relative(start, length), count = min((end === undefined ? length : relative(end, length)) - from, length - to);
    var step = from < to && to < from + count ? -1 : 1;
    if (step < 0) from += count - 1, to += count - 1;
    for (; count > 0; count--, from += step, to += step) move(target, from, to);
    return target;
  };
  generic.sort = function (compare) {
    if (compare !== undefined) callback(compare);
    var target = objectOf(this), length = toLength(target.length), values = [], i;
    for (i = 0; i < length; i++) if (i in target) put(values, values.length, target[i]);
    call(NativeArray.prototype.sort, values, compare);
    for (i = 0; i < values.length; i++) target[i] = values[i];
    for (; i < length; i++) if (i in target) delete target[i];
    return target;
  };
  generic.indexOf = function (wanted, start) {
    var source = objectOf(this), length = toLength(source.length);
    for (var i = length && relative(start, length); i < length; i++) if (i in source && source[i] === wanted) return i;
    return -1;
  };
  generic.lastIndexOf = function (wanted, start) {
    var source = objectOf(this), length = toLength(source.length);
    if (length === 0) return -1;
    var i = arguments.length > 1 ? toInteger(start) : length - 1;
    for (i = i < 0 ? length + i : min(i, length - 1); i >= 0; i--) if (i in source && source[i] === wanted) return i;
    return -1;
  };
  generic.includes = function (wanted, start) {
    var source = objectOf(this), length = toLength(source.length);
    for (var i = length && relative(start, length); i < length; i++) {
      var value = source[i];
      if (value === wanted || value !== value && wanted !== wanted) return true;
    }
    return false;
  };
  generic.at = function (index) {
    var source = objectOf(this), length = toLength(source.length);
    index = toInteger(index);
    if (index < 0) index += length;
    return index < 0 || index >= length ? undefined : source[index];
  };
  // A plain array with the proxy's elements, for the methods that only read.
  function copied(source) {
    var length = toLength(source.length), out = [];
    for (var i = 0; i < length; i++) put(out, i, source[i]);
    return out;
  }
  ['toLocaleString', 'toReversed', 'toSorted', 'toSpliced', 'with'].forEach(function (name) {
    var native = NativeArray.prototype[name];
    generic[name] = function (...args) { return call(native, copied(objectOf(this)), ...args); };
  });
  var join = NativeArray.prototype.join;
  var joining = [];
  generic.join = function (separator) {
    var source = objectOf(this);
    // An array met again inside itself is empty.
    for (var at = 0; at < joining.length; at++) if (joining[at] === source) return '';
    put(joining, joining.length, source);
    try {
      var length = toLength(source.length), values = [];
      separator = separator === undefined ? ',' : `${separator}`;
      for (var i = 0; i < length; i++) {
        var item = source[i];
        put(values, i, item === undefined || item === null ? '' : `${item}`);
      }
      return call(join, values, separator);
    } finally {
      joining.length--;
    }
  };
  generic['Array.toString'] = function () {
    var target = objectOf(this), own = target.join;
    return typeof own === 'function' ? call(own, target) : call(Object.prototype.toString, target);
  };
  var arrayIteratorPrototype = getPrototypeOf([][iteratorSymbol]());
  function walker(name, pick) {
    generic[name] = function () {
      var source = objectOf(this), index = 0;
      return create(arrayIteratorPrototype, {
        next: {
          value: function next() {
            if (source === undefined || index >= toLength(source.length)) return source = undefined, { value: undefined, done: true };
            return { value: pick(source, index++), done: false };
          }
        }
      });
    };
  }
  walker('values', function (source, index) { return source[index]; });
  walker('keys', function (source, index) { return index; });
  walker('entries', function (source, index) { return [index, source[index]]; });
  generic.iterate = function () {
    var method = this[iteratorSymbol];
    if (typeof method !== 'function') throw new TypeError('object is not iterable');
    var iterator = call(method, this);
    if (!isObject(iterator)) throw new TypeError('Result of the Symbol.iterator method is not an object');
    return iterator;
  };

  // `proxy.slice()` where the interpreter knows the method by name only.
  ['add', 'get', 'set', 'has', 'getTime', 'toString', 'toISOString', 'hasOwnProperty', 'propertyIsEnumerable', 'charAt', 'repeat', 'split',
    'toLowerCase', 'toUpperCase', 'trim', 'concat', 'fill', 'includes', 'indexOf', 'join', 'reverse', 'shift', 'slice', 'unshift'].forEach(function (name) {
    generic['call.' + name] = function (...args) {
      var method = this[name];
      if (typeof method !== 'function') throw new TypeError(`${name} is not a function`);
      return call(method, this, ...args);
    };
  });

  // `Object` functions that take a proxy.
  var ownKeys = Reflect.ownKeys, descriptorOf = Reflect.getOwnPropertyDescriptor;
  function enumerable(object, visit) {
    var keys = ownKeys(object);
    for (var i = 0; i < keys.length; i++) {
      var found = descriptorOf(object, keys[i]);
      if (found !== undefined && found.enumerable) visit(keys[i]);
    }
  }
  // `for (key in proxy)`: its enumerable keys, then those of its prototypes.
  generic['Object.forInKeys'] = function () {
    var out = [], seen = {}, object = this;
    while (object !== null) {
      var keys = ownKeys(object);
      for (var i = 0; i < keys.length; i++) {
        var key = keys[i];
        if (typeof key !== 'string' || seen['$' + key]) continue;
        var found = descriptorOf(object, key);
        if (found === undefined) continue;
        seen['$' + key] = true;
        if (found.enumerable) put(out, out.length, key);
      }
      object = getPrototypeOf(object);
    }
    return out;
  };
  function listing(name, pick) {
    generic['Object.' + name] = function () {
      var source = objectOf(this), out = [];
      enumerable(source, function (key) { if (typeof key === 'string') put(out, out.length, pick(source, key)); });
      return out;
    };
  }
  listing('keys', function (source, key) { return key; });
  listing('values', function (source, key) { return source[key]; });
  listing('entries', function (source, key) { return [key, source[key]]; });
  function named(name, kind) {
    generic['Object.' + name] = function () {
      var keys = ownKeys(this), out = [];
      for (var i = 0; i < keys.length; i++) if (typeof keys[i] === kind) put(out, out.length, keys[i]);
      return out;
    };
  }
  named('getOwnPropertyNames', 'string');
  named('getOwnPropertySymbols', 'symbol');
  generic['Object.assign'] = function (...sources) {
    var target = objectOf(this);
    for (var i = 0; i < sources.length; i++) {
      if (sources[i] === undefined || sources[i] === null) continue;
      var source = Object(sources[i]);
      enumerable(source, function (key) { target[key] = source[key]; });
    }
    return target;
  };
  generic['Object.getOwnPropertyDescriptors'] = function () {
    var keys = ownKeys(this), out = {};
    for (var i = 0; i < keys.length; i++) {
      var found = descriptorOf(this, keys[i]);
      if (found !== undefined) put(out, keys[i], found);
    }
    return out;
  };
  generic['Object.defineProperties'] = function (properties) {
    var target = this, all = [];
    enumerable(Object(properties), function (key) { put(all, all.length, [key, properties[key]]); });
    for (var i = 0; i < all.length; i++) defineProperty(target, all[i][0], all[i][1]);
    return target;
  };
  generic['Object.hasOwnProperty'] = generic['Object.hasOwn'] = function (key) {
    return descriptorOf(this, key) !== undefined;
  };
  generic['Object.propertyIsEnumerable'] = function (key) {
    var found = descriptorOf(this, key);
    return found !== undefined && found.enumerable;
  };
  generic['Object.defineProperty'] = function (key, descriptor) {
    if (!isObject(descriptor)) throw new TypeError('Property description must be an object');
    if (!Reflect.defineProperty(this, key, descriptor)) throw new TypeError(`Cannot define property ${String(key)}: refused by the proxy`);
    return this;
  };
  generic['Object.toString'] = function () {
    var tag = this[Symbol.toStringTag];
    return `[object ${typeof tag === 'string' ? tag : isArray(this) ? 'Array' : typeof this === 'function' ? 'Function' : 'Object'}]`;
  };
  function restrict(name, writable) {
    generic['Object.' + name] = function () {
      if (!Reflect.preventExtensions(this)) throw new TypeError(`Object.${name} was refused by the proxy`);
      var keys = ownKeys(this);
      for (var i = 0; i < keys.length; i++) {
        var found = descriptorOf(this, keys[i]);
        if (found !== undefined) defineProperty(this, keys[i], writable || !('value' in found) ? { configurable: false } : { configurable: false, writable: false });
      }
      return this;
    };
    generic['Object.' + (writable ? 'isSealed' : 'isFrozen')] = function () {
      if (Reflect.isExtensible(this)) return false;
      var keys = ownKeys(this);
      for (var i = 0; i < keys.length; i++) {
        var found = descriptorOf(this, keys[i]);
        if (found !== undefined && (found.configurable || !writable && found.writable)) return false;
      }
      return true;
    };
  }
  restrict('freeze', false);
  restrict('seal', true);
  // JSON.parse with a reviver, with the source text of each primitive for its `context`.
  function snapshot(text, value) {
    var at = 0, length = text.length;
    function skip() {
      while (at < length) {
        var c = call(charCodeAt, text, at);
        if (c === 32 || c === 9 || c === 10 || c === 13) at++; else break;
      }
    }
    function string() {
      at++;
      while (text[at] !== '"') at += text[at] === '\\' ? 2 : 1;
      at++;
    }
    function walk(value) {
      skip();
      var c = text[at], from = at;
      if (c === '{') {
        var entries = create(null), record = { value: value, entries: entries };
        at++;
        skip();
        if (text[at] === '}') { at++; return record; }
        for (;;) {
          skip();
          var start = at;
          string();
          var key = nativeParse(call(slice, text, start, at));
          skip();
          at++;
          entries[key] = walk(isObject(value) ? value[key] : undefined);
          skip();
          if (text[at++] === '}') return record;
        }
      }
      if (c === '[') {
        var elements = [], array = { value: value, elements: elements }, index = 0;
        at++;
        skip();
        if (text[at] === ']') { at++; return array; }
        for (;;) {
          elements[index] = walk(isObject(value) ? value[index] : undefined);
          index++;
          skip();
          if (text[at++] === ']') return array;
        }
      }
      if (c === '"') string();
      else while (at < length && ',]} \t\n\r'.indexOf(text[at]) < 0) at++;
      var source = call(slice, text, from, at);
      return { value: nativeParse(source), source: source };
    }
    return walk(value);
  }
  function internalize(holder, name, reviver, record) {
    var value = holder[name], context = {}, elements, entries;
    if (record !== undefined && is(record.value, value)) {
      if (!isObject(value)) put(context, 'source', record.source);
      elements = record.elements;
      entries = record.entries;
    }
    if (isObject(value)) {
      if (isArray(value)) {
        for (var i = 0, length = toLength(value.length); i < length; i++) {
          var key = `${i}`;
          var changed = internalize(value, key, reviver, elements !== undefined && i < elements.length ? elements[i] : undefined);
          if (changed === undefined) reflectDelete(value, key);
          else reflectDefine(value, key, { value: changed, writable: true, enumerable: true, configurable: true });
        }
      } else {
        var names = objectKeys(value);
        for (var at = 0; at < names.length; at++) {
          var changed = internalize(value, names[at], reviver, entries !== undefined ? entries[names[at]] : undefined);
          if (changed === undefined) reflectDelete(value, names[at]);
          else reflectDefine(value, names[at], { value: changed, writable: true, enumerable: true, configurable: true });
        }
      }
    }
    return call(reviver, holder, name, value, context);
  }
  generic.parseRevive = function (text, reviver) {
    var value = nativeParse(text), root = {};
    put(root, '', value);
    return internalize(root, '', reviver, snapshot(text, value));
  };
  // The property list of an array replacer of `JSON.stringify`, and a `space` that is an object.
  generic.jsonPrepare = function (replacer, space) {
    var list;
    if (isObject(replacer) && typeof replacer !== 'function' && isArray(replacer)) {
      list = [];
      for (var i = 0, length = toLength(replacer.length); i < length; i++) {
        var item = replacer[i], name;
        if (typeof item === 'string') name = item;
        else if (typeof item === 'number') name = `${item}`;
        else if (isObject(item) && wrapperKind(item) !== '') name = `${item}`;
        else continue;
        if (list.indexOf(name) < 0) list.push(name);
      }
    }
    if (isObject(space)) {
      var kind = wrapperKind(space);
      if (kind === 'number') space = +space;
      else if (kind === 'string') space = `${space}`;
    }
    return [list, space];
  };
  // What `JSON.stringify` walks in place of a proxy: a plain copy of what it shows.
  generic.jsonCopy = function (key) {
    var value = this, method = value.toJSON;
    if (typeof method === 'function') value = call(method, value, key);
    if (!isObject(value) || typeof value === 'function' || !generic.isProxy(value)) return value;
    if (isArray(value)) return copied(value);
    var out = {};
    enumerable(value, function (name) { if (typeof name === 'string') put(out, name, value[name]); });
    return out;
  };

  // Promise
  function capability(constructor) {
    if (!isConstructor(constructor)) throw new TypeError('Promise method called on a value that is not a constructor');
    var made = { promise: undefined, resolve: undefined, reject: undefined };
    made.promise = new constructor(function (resolve, reject) {
      if (made.resolve !== undefined || made.reject !== undefined) throw new TypeError('Promise executor called twice');
      made.resolve = resolve;
      made.reject = reject;
    });
    if (typeof made.resolve !== 'function' || typeof made.reject !== 'function') throw new TypeError('Promise resolve or reject function is not callable');
    return made;
  }
  function reaction(handler, made, fallback) {
    if (typeof handler !== 'function') return fallback;
    return (value) => {
      var result;
      try {
        result = handler(value);
      } catch (error) {
        return void call(made.reject, undefined, error);
      }
      call(made.resolve, undefined, result);
    };
  }
  function settled(constructor, value) {
    if (isPromise(value) && value.constructor === constructor) return value;
    var made = capability(constructor);
    call(made.resolve, undefined, value);
    return made.promise;
  }
  generic.then = function (onFulfilled, onRejected) {
    if (!isPromise(this)) throw new TypeError('Promise.prototype.then called on incompatible receiver');
    var constructor = speciesConstructor(this, NativePromise);
    if (constructor === NativePromise) return performThen(this, onFulfilled, onRejected);
    var made = capability(constructor);
    performThen(this, reaction(onFulfilled, made, made.resolve), reaction(onRejected, made, made.reject));
    return made.promise;
  };
  generic.catch = function (onRejected) {
    return this.then(undefined, onRejected);
  };
  generic.finally = function (onFinally) {
    if (!isObject(this)) throw new TypeError('Promise.prototype.finally called on a non-object');
    var constructor = speciesConstructor(this, NativePromise);
    if (typeof onFinally !== 'function') return this.then(onFinally, onFinally);
    return this.then(
      (value) => settled(constructor, onFinally()).then(() => value),
      (reason) => settled(constructor, onFinally()).then(() => { throw reason; }));
  };
  generic.resolve_static = function (value) {
    if (!isObject(this)) throw new TypeError('Promise.resolve called on a non-object');
    return settled(this, value);
  };
  generic.reject_static = function (reason) {
    var made = capability(this);
    call(made.reject, undefined, reason);
    return made.promise;
  };
  generic.withResolvers = function () {
    return capability(this);
  };
  function once(run) {
    var called = false;
    return (value) => {
      if (called) return;
      called = true;
      run(value);
    };
  }
  // `each(index, made, values, finish)` returns the two handlers for one input.
  function combinator(each, end) {
    return function (items) {
      var constructor = this, made = capability(constructor), values = [], left = 1, index = 0;
      function finish() {
        if (--left === 0) end(made, values);
      }
      try {
        var resolve = constructor.resolve;
        if (typeof resolve !== 'function') throw new TypeError('Promise.resolve is not a function');
        for (var item of items) {
          var next = call(resolve, constructor, item);
          put(values, index, undefined);
          left++;
          var handlers = each(index++, made, values, finish);
          next.then(handlers[0], handlers[1]);
        }
        finish();
      } catch (error) {
        call(made.reject, undefined, error);
      }
      return made.promise;
    };
  }
  // Map, Set, WeakMap and WeakSet made from an iterable
  generic.fillMap = function (items) {
    var adder = this.set;
    if (typeof adder !== 'function') throw new TypeError('set is not a function');
    for (var entry of items) {
      if (!isObject(entry)) throw new TypeError('Iterator value is not an entry object');
      call(adder, this, entry[0], entry[1]);
    }
    return this;
  };
  generic.fillSet = function (items) {
    var adder = this.add;
    if (typeof adder !== 'function') throw new TypeError('add is not a function');
    for (var item of items) call(adder, this, item);
    return this;
  };
  function fulfillWithValues(made, values) {
    call(made.resolve, undefined, values);
  }
  function store(values, index, finish, wrap) {
    return function (value) {
      values[index] = wrap ? wrap(value) : value;
      finish();
    };
  }
  generic.all = combinator(function (index, made, values, finish) {
    return [once(store(values, index, finish)), made.reject];
  }, fulfillWithValues);
  generic.allSettled = combinator(function (index, made, values, finish) {
    var called = false;
    function side(wrap) {
      return (value) => {
        if (called) return;
        called = true;
        values[index] = wrap(value);
        finish();
      };
    }
    return [
      side(function (value) { return { status: 'fulfilled', value: value }; }),
      side(function (reason) { return { status: 'rejected', reason: reason }; })
    ];
  }, fulfillWithValues);
  generic.any = combinator(function (index, made, errors, finish) {
    return [made.resolve, once(store(errors, index, finish))];
  }, function (made, errors) {
    call(made.reject, undefined, new AggregateError(errors, 'All promises were rejected'));
  });
  generic.race = combinator(function (index, made) {
    return [made.resolve, made.reject];
  }, function () {});
  defineProperty(NativePromise, 'try', {
    writable: true, enumerable: false, configurable: true,
    value: {
      try(action, ...args) {
        if (!isObject(this)) throw new TypeError('Promise.try called on a non-object');
        var made = capability(this);
        try {
          call(made.resolve, undefined, action(...args));
        } catch (error) {
          call(made.reject, undefined, error);
        }
        return made.promise;
      }
    }.try
  });
})();
