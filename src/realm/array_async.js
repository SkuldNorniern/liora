// liora:self-hosted
// Array.fromAsync and Date.prototype.toTemporalInstant, self-hosted.
(function () {
  'use strict';
  // A page may replace these later.
  var Object = globalThis.Object, Array = globalThis.Array, Reflect = globalThis.Reflect, TypeError = globalThis.TypeError;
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
  var asyncIteratorSymbol = Symbol.asyncIterator, iteratorSymbol = Symbol.iterator;
  var objectOf = Object, min = Math.min, max = Math.max, trunc = Math.trunc, safe = Number.MAX_SAFE_INTEGER;
  var walk = {
    async walk(items, mapper, thisArg) {
      if (mapper !== undefined && typeof mapper !== 'function') throw new TypeError('Array.fromAsync: the mapper is not a function');
      var later = method(items, asyncIteratorSymbol);
      var now = later === undefined ? method(items, iteratorSymbol) : undefined;
      var list, index = 0;
      if (later !== undefined || now !== undefined) {
        list = isConstructor(this) ? new this() : [];
        var iterator = call(later === undefined ? now : later, items);
        if (iterator === null || typeof iterator !== 'object' && typeof iterator !== 'function') throw new TypeError('Array.fromAsync: the iterator is not an object');
        var next = iterator.next;
        for (;;) {
          var step = call(next, iterator);
          if (later !== undefined) step = await step;
          if (step === null || typeof step !== 'object' && typeof step !== 'function') throw new TypeError('Array.fromAsync: the iterator result is not an object');
          if (step.done) break;
          var value = step.value;
          try {
            if (later === undefined) value = await value;
            if (mapper !== undefined) value = await call(mapper, thisArg, value, index);
            put(list, index, value);
          } catch (error) {
            try {
              var close = iterator.return;
              if (close !== undefined && close !== null) {
                var closed = call(close, iterator);
                if (later !== undefined) await closed;
              }
            } catch (ignored) {}
            throw error;
          }
          index++;
        }
      } else {
        var source = objectOf(items);
        var length = +source.length;
        length = length !== length ? 0 : min(max(trunc(length), 0), safe);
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
