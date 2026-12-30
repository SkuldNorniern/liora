// liora:self-hosted
// `ShadowRealm`: code of another realm, reached only through primitives and wrapped functions.
(function () {
  'use strict';
  var natives = globalThis.liora_shadow;
  delete globalThis.liora_shadow;
  var open = natives.open, isRealm = natives.isRealm, evaluate = natives.evaluate, wrapperOf = natives.wrapperOf, describe = natives.describe;
  var apply = Reflect.apply, define = Object.defineProperty, hasOwn = Object.prototype.hasOwnProperty;
  var trunc = Math.trunc, max = Math.max, TypeErrorCtor = TypeError, ObjectCtor = Object, PromiseCtor = Promise, then = Promise.prototype.then;

  function refuse(message) {
    throw new TypeErrorCtor(message);
  }

  function named(wrapped, target) {
    var length = 0, name;
    try {
      if (apply(hasOwn, target, ['length'])) {
        var given = target.length;
        if (typeof given === 'number') length = given !== given ? 0 : max(trunc(given), 0) + 0;
      }
      name = target.name;
    } catch (error) {
      refuse('Cannot wrap the function: ' + describe(error));
    }
    define(wrapped, 'length', { value: length, writable: false, enumerable: false, configurable: true });
    define(wrapped, 'name', { value: typeof name === 'string' ? name : '', writable: false, enumerable: false, configurable: true });
    return wrapped;
  }

  // What this realm gets for a value of another one.
  function wrap(value) {
    if (typeof value !== 'function') {
      if (value === null || typeof value !== 'object' && ObjectCtor(value) !== value) return value;
      refuse('Only primitives and functions can pass between realms');
    }
    var target = value;
    return named({
      wrapped(...args) {
        var theirs = wrapperOf(target), receiver, result;
        if (theirs === undefined) refuse('The wrapped function is a revoked proxy');
        try {
          for (var i = 0; i < args.length; i++) args[i] = theirs(args[i]);
          receiver = theirs(this);
        } catch (error) {
          refuse(describe(error));
        }
        try {
          result = apply(target, receiver, args);
        } catch (error) {
          refuse('The wrapped function threw: ' + describe(error));
        }
        return wrap(result);
      }
    }.wrapped, target);
  }
  natives.keep(wrap);

  function ShadowRealm() {
    if (new.target === undefined) refuse("Constructor ShadowRealm requires 'new'");
    open(this);
  }

  function checked(value, method) {
    if (!isRealm(value)) refuse('ShadowRealm.prototype.' + method + ' called on incompatible receiver');
  }

  var methods = {
    evaluate(sourceText) {
      checked(this, 'evaluate');
      if (typeof sourceText !== 'string') refuse('The code to evaluate must be a string');
      return wrap(evaluate(this, sourceText));
    },
    importValue(specifier, exportName) {
      checked(this, 'importValue');
      var name = `${specifier}`;
      if (typeof exportName !== 'string') refuse('The name of the export must be a string');
      var load = natives.importer(this);
      return new PromiseCtor(function (resolve, reject) {
        var failed = function (error) {
          reject(new TypeErrorCtor('Cannot import ' + name + ': ' + describe(error)));
        };
        if (load === undefined) return failed('modules are not available in a ShadowRealm');
        apply(then, load(name), [function (namespace) {
          try {
            if (!apply(hasOwn, namespace, [exportName])) refuse('it has no export ' + exportName);
            resolve(wrap(namespace[exportName]));
          } catch (error) {
            failed(error);
          }
        }, failed]);
      });
    }
  };
  var prototype = ShadowRealm.prototype;
  define(ShadowRealm, 'prototype', { writable: false });
  define(prototype, 'constructor', { value: ShadowRealm, writable: true, enumerable: false, configurable: true });
  define(prototype, 'evaluate', { value: methods.evaluate, writable: true, enumerable: false, configurable: true });
  define(prototype, 'importValue', { value: methods.importValue, writable: true, enumerable: false, configurable: true });
  define(prototype, Symbol.toStringTag, { value: 'ShadowRealm', writable: false, enumerable: false, configurable: true });
  define(globalThis, 'ShadowRealm', { value: ShadowRealm, writable: true, enumerable: false, configurable: true });
})();
