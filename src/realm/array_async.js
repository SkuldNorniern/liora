// liora:self-hosted
// Array.fromAsync and Date.prototype.toTemporalInstant, self-hosted.
(function () {
  'use strict';
  function isConstructor(value) {
    try {
      Reflect.construct(Object, [], value);
      return true;
    } catch (error) {
      return false;
    }
  }
  function method(items, key) {
    var found = items[key];
    if (found === undefined || found === null) return undefined;
    if (typeof found !== 'function') throw new TypeError('Array.fromAsync: the iterator method is not a function');
    return found;
  }
  function put(list, index, value) {
    Object.defineProperty(list, index, { value: value, writable: true, enumerable: true, configurable: true });
  }
  var call = Function.prototype.call.bind(Function.prototype.call);
  Object.defineProperty(Array, 'fromAsync', {
    writable: true, enumerable: false, configurable: true,
    value: {
      fromAsync(items, mapper = undefined, thisArg = undefined) {
        return call(walk, this, items, mapper, thisArg);
      }
    }.fromAsync
  });
  var walk = {
      async walk(items, mapper, thisArg) {
        if (mapper !== undefined && typeof mapper !== 'function') throw new TypeError('Array.fromAsync: the mapper is not a function');
        var later = method(items, Symbol.asyncIterator);
        var now = later === undefined ? method(items, Symbol.iterator) : undefined;
        var list, index = 0;
        if (later !== undefined || now !== undefined) {
          list = isConstructor(this) ? new this() : [];
          var walked = later !== undefined
            ? { [Symbol.asyncIterator]: function () { return call(later, items); } }
            : { [Symbol.iterator]: function () { return call(now, items); } };
          for await (var item of walked) {
            put(list, index, mapper === undefined ? item : await call(mapper, thisArg, item, index));
            index++;
          }
        } else {
          var source = Object(items);
          var length = Math.min(Math.max(Math.trunc(Number(source.length)) || 0, 0), Number.MAX_SAFE_INTEGER);
          list = isConstructor(this) ? new this(length) : Array(length);
          for (; index < length; index++) {
            var value = await source[index];
            put(list, index, mapper === undefined ? value : await call(mapper, thisArg, value, index));
          }
        }
        list.length = index;
        return list;
      }
  }.walk;
  var getTime = Date.prototype.getTime;
  Object.defineProperty(Date.prototype, 'toTemporalInstant', {
    writable: true, enumerable: false, configurable: true,
    value: {
      toTemporalInstant() {
        return Temporal.Instant.fromEpochMilliseconds(call(getTime, this));
      }
    }.toTemporalInstant
  });
})();
