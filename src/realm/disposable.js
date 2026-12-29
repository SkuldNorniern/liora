// liora:self-hosted
// Explicit resource management: SuppressedError, DisposableStack, AsyncDisposableStack, and
// what `using` declarations run.
(function () {
  'use strict';
  var call = Function.prototype.call.bind(Function.prototype.call);
  var apply = Reflect.apply;
  var define = Object.defineProperty;
  var push = Function.prototype.call.bind(Array.prototype.push);
  var NativePromise = Promise;
  var promiseThen = Promise.prototype.then;
  var promiseResolve = Promise.resolve;
  var symbolDispose = Symbol.dispose;
  var symbolAsyncDispose = Symbol.asyncDispose;

  function hide(target, key, value) {
    define(target, key, { value: value, writable: true, enumerable: false, configurable: true });
  }

  function isObject(value) {
    return typeof value === 'object' && value !== null || typeof value === 'function';
  }

  function SuppressedError(error, suppressed, message) {
    var target = new.target === undefined ? SuppressedError : new.target;
    var proto = target.prototype;
    if (!isObject(proto)) proto = SuppressedError.prototype;
    var made = new Error();
    Object.setPrototypeOf(made, proto);
    if (message !== undefined) hide(made, 'message', String(message));
    hide(made, 'error', error);
    hide(made, 'suppressed', suppressed);
    return made;
  }
  define(SuppressedError, 'length', { value: 3, writable: false, enumerable: false, configurable: true });
  Object.setPrototypeOf(SuppressedError, Error);
  var suppressedProto = Object.create(Error.prototype);
  define(SuppressedError, 'prototype', { value: suppressedProto, writable: false, enumerable: false, configurable: false });
  hide(suppressedProto, 'constructor', SuppressedError);
  hide(suppressedProto, 'name', 'SuppressedError');
  hide(suppressedProto, 'message', '');
  hide(globalThis, 'SuppressedError', SuppressedError);

  function getMethod(value, key) {
    var method = value[key];
    if (method === undefined || method === null) return undefined;
    if (typeof method !== 'function') throw new TypeError('The disposal method is not a function');
    return method;
  }

  function addResource(list, value, hint) {
    if (value === undefined || value === null) {
      if (hint === 1) push(list, { value: undefined, method: undefined, hint: 1, fallback: false });
      return;
    }
    if (!isObject(value)) throw new TypeError('A resource to dispose of must be an object');
    var method, fallback = false;
    if (hint === 1) {
      method = getMethod(value, symbolAsyncDispose);
      if (method === undefined) {
        method = getMethod(value, symbolDispose);
        fallback = method !== undefined;
      }
    } else {
      method = getMethod(value, symbolDispose);
    }
    if (method === undefined) throw new TypeError('The resource has no disposal method');
    push(list, { value: value, method: method, hint: hint, fallback: fallback });
  }

  function addClosure(list, closure, hint) {
    push(list, { value: undefined, method: closure, hint: hint, fallback: false });
  }

  function disposeSync(list, threw, error) {
    for (var i = list.length - 1; i >= 0; i--) {
      var resource = list[i];
      try {
        apply(resource.method, resource.value, []);
      } catch (thrown) {
        if (threw) {
          error = new SuppressedError(thrown, error);
        } else {
          threw = true;
          error = thrown;
        }
      }
    }
    list.length = 0;
    if (threw) throw error;
  }

  async function disposeAsync(list, threw, error) {
    var needsAwait = false, hasAwaited = false;
    for (var i = list.length - 1; i >= 0; i--) {
      var resource = list[i];
      if (resource.hint === 0 && needsAwait && !hasAwaited) {
        await undefined;
        needsAwait = false;
      }
      if (resource.method === undefined) {
        needsAwait = true;
        continue;
      }
      try {
        var result = apply(resource.method, resource.value, []);
        if (resource.hint === 1) {
          await (resource.fallback ? undefined : result);
          hasAwaited = true;
        }
      } catch (thrown) {
        if (threw) {
          error = new SuppressedError(thrown, error);
        } else {
          threw = true;
          error = thrown;
        }
      }
    }
    list.length = 0;
    if (needsAwait && !hasAwaited) await undefined;
    if (threw) throw error;
  }

  var Stack = {
    open: function () {
      return { list: [], threw: false, error: undefined };
    },
    add: function (stack, value, hint) {
      addResource(stack.list, value, hint);
    },
    fail: function (stack, error) {
      stack.threw = true;
      stack.error = error;
    },
    close: function (stack) {
      if (stack.list.length === 0 && !stack.threw) return;
      disposeSync(stack.list, stack.threw, stack.error);
    },
    closeAsync: function (stack) {
      var list = stack.list;
      for (var i = 0; i < list.length; i++) {
        if (list[i].hint === 1) return disposeAsync(list, stack.threw, stack.error);
      }
      Stack.close(stack);
    }
  };
  __liora_using_install(Stack);

  class DisposableStack {
    #list = [];
    #disposed = false;

    use(value) {
      var list = this.#list;
      if (this.#disposed) throw new ReferenceError('The stack is disposed');
      addResource(list, value, 0);
      return value;
    }
    adopt(value, onDispose) {
      var list = this.#list;
      if (this.#disposed) throw new ReferenceError('The stack is disposed');
      if (typeof onDispose !== 'function') throw new TypeError('onDispose is not a function');
      addClosure(list, function () { onDispose(value); }, 0);
      return value;
    }
    defer(onDispose) {
      var list = this.#list;
      if (this.#disposed) throw new ReferenceError('The stack is disposed');
      if (typeof onDispose !== 'function') throw new TypeError('onDispose is not a function');
      addClosure(list, function () { onDispose(); }, 0);
    }
    dispose() {
      var list = this.#list;
      if (this.#disposed) return;
      this.#disposed = true;
      disposeSync(list, false, undefined);
    }
    move() {
      var list = this.#list;
      if (this.#disposed) throw new ReferenceError('The stack is disposed');
      var moved = new DisposableStack();
      moved.#list = list;
      this.#list = [];
      this.#disposed = true;
      return moved;
    }
    get disposed() {
      return this.#disposed;
    }
  }
  hide(DisposableStack.prototype, symbolDispose, DisposableStack.prototype.dispose);
  define(DisposableStack.prototype, Symbol.toStringTag, { value: 'DisposableStack', writable: false, enumerable: false, configurable: true });
  hide(globalThis, 'DisposableStack', DisposableStack);

  class AsyncDisposableStack {
    #list = [];
    #disposed = false;

    use(value) {
      var list = this.#list;
      if (this.#disposed) throw new ReferenceError('The stack is disposed');
      addResource(list, value, 1);
      return value;
    }
    adopt(value, onDispose) {
      var list = this.#list;
      if (this.#disposed) throw new ReferenceError('The stack is disposed');
      if (typeof onDispose !== 'function') throw new TypeError('onDispose is not a function');
      addClosure(list, function () { return onDispose(value); }, 1);
      return value;
    }
    defer(onDispose) {
      var list = this.#list;
      if (this.#disposed) throw new ReferenceError('The stack is disposed');
      if (typeof onDispose !== 'function') throw new TypeError('onDispose is not a function');
      addClosure(list, function () { return onDispose(); }, 1);
    }
    async disposeAsync() {
      var list = this.#list;
      if (this.#disposed) return;
      this.#disposed = true;
      await disposeAsync(list, false, undefined);
    }
    move() {
      var list = this.#list;
      if (this.#disposed) throw new ReferenceError('The stack is disposed');
      var moved = new AsyncDisposableStack();
      moved.#list = list;
      this.#list = [];
      this.#disposed = true;
      return moved;
    }
    get disposed() {
      return this.#disposed;
    }
  }
  hide(AsyncDisposableStack.prototype, symbolAsyncDispose, AsyncDisposableStack.prototype.disposeAsync);
  define(AsyncDisposableStack.prototype, Symbol.toStringTag, { value: 'AsyncDisposableStack', writable: false, enumerable: false, configurable: true });
  hide(globalThis, 'AsyncDisposableStack', AsyncDisposableStack);

  var asyncIteratorPrototype = Object.getPrototypeOf(Object.getPrototypeOf(async function* () {}.prototype));
  hide(asyncIteratorPrototype, symbolAsyncDispose, {
    [symbolAsyncDispose]() {
      var self = this;
      return new NativePromise(function (resolve, reject) {
        var method;
        try {
          method = getMethod(self, 'return');
          if (method === undefined) {
            resolve(undefined);
            return;
          }
          var result = call(method, self, undefined);
          call(promiseThen, call(promiseResolve, NativePromise, result), function () { resolve(undefined); }, reject);
        } catch (error) {
          reject(error);
        }
      });
    }
  }[symbolAsyncDispose]);
})();
