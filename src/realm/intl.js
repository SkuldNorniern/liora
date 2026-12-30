// liora:self-hosted
// ECMA-402 internationalization, self-hosted. Formats follow English (and
// Korean where they differ) conventions.
(function () {
  'use strict';
  // A page may replace these later.
  var Object = globalThis.Object, Array = globalThis.Array, String = globalThis.String, Number = globalThis.Number, Boolean = globalThis.Boolean, Symbol = globalThis.Symbol, Date = globalThis.Date, TypeError = globalThis.TypeError, RangeError = globalThis.RangeError;
  var define = Object.defineProperty;
  function hidden(target, name, value) {
    define(target, name, { value: value, writable: true, enumerable: false, configurable: true });
  }

  var zone = globalThis.liora_zone;
  delete globalThis.liora_zone;
  var natives = globalThis.liora_temporal;
  delete globalThis.liora_temporal;

  // ---- locales -------------------------------------------------------------
  var N = globalThis.liora_intl;
  delete globalThis.liora_intl;
  var isLocale, tagOf;
  function canonical(tag) {
    var text = N.canon(tag);
    if (text === undefined) throw new RangeError('Incorrect locale information provided');
    return text;
  }
  function localeList(locales) {
    if (locales === undefined) return [];
    if (typeof locales === 'string' || isLocale(locales)) return [canonical(isLocale(locales) ? tagOf(locales) : locales)];
    if (locales === null) throw new TypeError('Cannot convert undefined or null to object');
    var list = [];
    var object = Object(locales);
    var length = Math.min(Math.max(Math.trunc(Number(object.length)) || 0, 0), 9007199254740991);
    for (var i = 0; i < length; i++) {
      if (!(i in object)) continue;
      var value = object[i];
      if (typeof value !== 'string' && (typeof value !== 'object' || value === null) && typeof value !== 'function') throw new TypeError('Language tag must be a string or an object');
      var c = canonical(isLocale(value) ? tagOf(value) : `${value}`);
      if (!has(list, c)) append(list, c);
    }
    return list;
  }
  var defaultLocale = (function () {
    var nav = typeof navigator !== 'undefined' && navigator && navigator.language;
    try { return nav ? canonical(nav) : 'en-US'; } catch (e) { return 'en-US'; }
  })();
  function language(locale) { return locale.split('-')[0]; }
  function options(value) {
    if (value === undefined) return Object.create(null);
    if (value === null) throw new TypeError('Options must be an object');
    return Object(value);
  }
  function has(list, value) {
    for (var i = 0; i < list.length; i++) if (list[i] === value) return true;
    return false;
  }
  function append(list, value) {
    define(list, list.length, { value: value, writable: true, enumerable: true, configurable: true });
  }
  function getOption(opts, name, allowed, fallback) {
    var value = opts[name];
    if (value === undefined) return fallback;
    value = typeof allowed === 'boolean' ? Boolean(value) : `${value}`;
    if (Array.isArray(allowed) && !has(allowed, value)) throw new RangeError('Value ' + value + ' out of range for ' + name);
    return value;
  }
  function getNumber(opts, name, min, max, fallback) {
    var value = opts[name];
    if (value === undefined) return fallback;
    value = Number(value);
    if (isNaN(value) || value < min || value > max) throw new RangeError(name + ' value is out of range.');
    return Math.floor(value);
  }

  // ---- numbers -------------------------------------------------------------
  var apply = Reflect.apply, wmGet = WeakMap.prototype.get, wmSet = WeakMap.prototype.set;
  var nfSlots = new WeakMap(), prSlots = new WeakMap();
  var legacySymbol = Symbol('IntlLegacyConstructedSymbol');
  var hasInstance = Function.prototype[Symbol.hasInstance];
  function isNumberFormat(o) { return apply(hasInstance, NumberFormat, [o]); }
  function slotOf(map, o, what) {
    var r = (typeof o === 'object' || typeof o === 'function') && o !== null ? apply(wmGet, map, [o]) : undefined;
    if (r === undefined && (map === nfSlots ? isNumberFormat : isDateTimeFormat)(o) && typeof o === 'object' && o !== null) {
      var inner = o[legacySymbol];
      if (typeof inner === 'object' && inner !== null) r = apply(wmGet, map, [inner]);
    }
    if (r === undefined) throw new TypeError('Method called on incompatible receiver: not an Intl.' + what);
    return r;
  }
  function toPrimitiveNumber(x) {
    if ((typeof x !== 'object' || x === null) && typeof x !== 'function') return x;
    var exotic = x[Symbol.toPrimitive];
    if (exotic !== undefined && exotic !== null) {
      if (typeof exotic !== 'function') throw new TypeError('Symbol.toPrimitive is not a function');
      var p = apply(exotic, x, ['number']);
      if ((typeof p !== 'object' || p === null) && typeof p !== 'function') return p;
      throw new TypeError('Cannot convert object to primitive value');
    }
    var order = ['valueOf', 'toString'];
    for (var i = 0; i < 2; i++) {
      var method = x[order[i]];
      if (typeof method === 'function') {
        var v = apply(method, x, []);
        if ((typeof v !== 'object' || v === null) && typeof v !== 'function') return v;
      }
    }
    throw new TypeError('Cannot convert object to primitive value');
  }
  function mathValue(x) {
    var p = toPrimitiveNumber(x);
    if (typeof p === 'bigint') return String(p) + 'n';
    if (typeof p === 'string') return p;
    var n = Number(p);
    return n === 0 && 1 / n < 0 ? '-0' : String(n);
  }
  function digitOption(o, name, min, max, fallback) {
    var value = o[name];
    return value === undefined ? fallback : defaultNumber(value, min, max, fallback, name);
  }
  function defaultNumber(value, min, max, fallback, name) {
    if (value === undefined) return fallback;
    value = Number(value);
    if (value !== value || value < min || value > max) throw new RangeError(name + ' value is out of range.');
    return Math.floor(value);
  }
  function bestAvailable(base) {
    for (;;) {
      if (N.avail(base) !== undefined) return base;
      var i = base.lastIndexOf('-');
      if (i < 0) return undefined;
      if (i >= 2 && base.charAt(i - 2) === '-') i -= 2;
      base = base.slice(0, i);
    }
  }
  function splitExtension(tag) {
    var i = tag.search(/-[0-9a-z](-|$)/);
    return i < 0 ? { base: tag, ext: '' } : { base: tag.slice(0, i), ext: tag.slice(i) };
  }
  var fallbackKept;
  function fallbackLocale() { return fallbackKept || (fallbackKept = bestAvailable(defaultLocale) || 'en-US'); }
  function resolveLocale(locales) {
    var list = localeList(locales);
    return list.length ? list[0] : defaultLocale;
  }
  var supportedLocalesOf = {
    supportedLocalesOf(locales) {
      var list = localeList(locales);
      getOption(options(arguments[1]), 'localeMatcher', ['lookup', 'best fit'], 'best fit');
      var kept = [];
      for (var i = 0; i < list.length; i++) if (bestAvailable(splitExtension(list[i]).base) !== undefined) append(kept, list[i]);
      return kept;
    },
  }.supportedLocalesOf;
  var supportedAnyOf = {
    supportedLocalesOf(locales) {
      var list = localeList(locales);
      getOption(options(arguments[1]), 'localeMatcher', ['lookup', 'best fit'], 'best fit');
      var kept = [];
      for (var i = 0; i < list.length; i++) if (list[i] !== 'zxx' && list[i].slice(0, 4) !== 'zxx-') append(kept, list[i]);
      return kept;
    },
  }.supportedLocalesOf;
  var supportedKnown = {
    supportedLocalesOf(locales) {
      var list = localeList(locales);
      getOption(options(arguments[1]), 'localeMatcher', ['lookup', 'best fit'], 'best fit');
      var kept = [];
      for (var i = 0; i < list.length; i++) if (languageKnown(splitExtension(list[i]).base)) append(kept, list[i]);
      return kept;
    },
  }.supportedLocalesOf;
  function resolveData(locales) {
    var list = localeList(locales);
    for (var i = 0; i < list.length; i++) {
      var parts = splitExtension(list[i]);
      var best = bestAvailable(parts.base);
      if (best !== undefined) return best + parts.ext;
    }
    return fallbackLocale();
  }
  function matcherOption(o) { return getOption(o, 'localeMatcher', ['lookup', 'best fit'], 'best fit'); }
  function numberingExtension(ext) {
    var m = /-u(?:-[a-z0-9]{3,8})*?(?:-[a-z0-9]{2}(?:-[a-z0-9]{3,8})*?)*?-nu-([a-z0-9]{3,8}(?:-[a-z0-9]{3,8})*)/.exec(ext.replace(/-[a-wyz0-9](?:-[a-z0-9]{1,8})+/g, function (s, off) { return s.charAt(1) === 'u' && s.charAt(2) === '-' ? s : ''; }));
    return m ? m[1].split(/-(?=[a-z0-9]{2}-|[a-z0-9]{2}$)/)[0] : undefined;
  }
  function resolveNumbering(locales, optionValue) {
    var list = localeList(locales);
    var found, parts;
    for (var i = 0; i < list.length && found === undefined; i++) {
      parts = splitExtension(list[i]);
      found = bestAvailable(parts.base);
    }
    if (found === undefined) { found = fallbackLocale(); parts = { ext: '' }; }
    var value = N.nuDefault(found), addition = '';
    var requested = numberingExtension(parts.ext);
    if (requested !== undefined && requested !== '' && N.nuKnown(requested) !== undefined) { value = requested; addition = '-u-nu-' + requested; }
    if (optionValue !== undefined && N.nuKnown(optionValue) !== undefined && optionValue !== value) { value = optionValue; addition = ''; }
    return { data: found, locale: found + addition, numberingSystem: value, ext: parts.ext };
  }
  function numberingOption(o) {
    var value = o.numberingSystem;
    if (value === undefined) return undefined;
    value = String(value);
    if (!typeRule.test(value)) throw new RangeError('Invalid numberingSystem : ' + value);
    return value.toLowerCase();
  }
  var typeRule = /^[a-z0-9]{3,8}(-[a-z0-9]{3,8})*$/i;
  var simpleUnits = ['acre', 'bit', 'byte', 'celsius', 'centimeter', 'day', 'degree', 'fahrenheit', 'fluid-ounce', 'foot', 'gallon', 'gigabit', 'gigabyte', 'gram', 'hectare', 'hour', 'inch', 'kilobit', 'kilobyte', 'kilogram', 'kilometer', 'liter', 'megabit', 'megabyte', 'meter', 'microsecond', 'mile', 'mile-scandinavian', 'milliliter', 'millimeter', 'millisecond', 'minute', 'month', 'nanosecond', 'ounce', 'percent', 'petabyte', 'pound', 'second', 'stone', 'terabit', 'terabyte', 'week', 'yard', 'year'];
  function wellFormedUnit(unit) {
    if (simpleUnits.indexOf(unit) >= 0) return true;
    var i = unit.indexOf('-per-');
    return i > 0 && unit.indexOf('-per-', i + 1) < 0 && simpleUnits.indexOf(unit.slice(0, i)) >= 0 && simpleUnits.indexOf(unit.slice(i + 5)) >= 0;
  }
  var roundingIncrements = [1, 2, 5, 10, 20, 25, 50, 100, 200, 250, 500, 1000, 2000, 2500, 5000];
  function digitOptions(r, o, mnfdDefault, mxfdDefault, notation) {
    var mnid = digitOption(o, 'minimumIntegerDigits', 1, 21, 1);
    var mnfd = o.minimumFractionDigits, mxfd = o.maximumFractionDigits, mnsd = o.minimumSignificantDigits, mxsd = o.maximumSignificantDigits;
    r.minimumIntegerDigits = mnid;
    var increment = digitOption(o, 'roundingIncrement', 1, 5000, 1);
    if (!has(roundingIncrements, increment)) throw new RangeError('roundingIncrement value is out of range.');
    var mode = getOption(o, 'roundingMode', ['ceil', 'floor', 'expand', 'trunc', 'halfCeil', 'halfFloor', 'halfExpand', 'halfTrunc', 'halfEven'], 'halfExpand');
    var priority = getOption(o, 'roundingPriority', ['auto', 'morePrecision', 'lessPrecision'], 'auto');
    if (increment !== 1) mxfdDefault = mnfdDefault;
    r.roundingIncrement = increment; r.roundingMode = mode; r.roundingPriority = priority;
    var strip = getOption(o, 'trailingZeroDisplay', ['auto', 'stripIfInteger'], 'auto');
    r.trailingZeroDisplay = strip;
    var hasSd = mnsd !== undefined || mxsd !== undefined, hasFd = mnfd !== undefined || mxfd !== undefined;
    var needSd = true, needFd = true;
    if (priority === 'auto') {
      needSd = hasSd;
      if (needSd || (!hasFd && notation === 'compact')) needFd = false;
    }
    if (needSd) {
      if (hasSd) {
        mnsd = defaultNumber(mnsd, 1, 21, 1, 'minimumSignificantDigits');
        mxsd = defaultNumber(mxsd, mnsd, 21, 21, 'maximumSignificantDigits');
        r.minimumSignificantDigits = mnsd; r.maximumSignificantDigits = mxsd;
      } else { r.minimumSignificantDigits = 1; r.maximumSignificantDigits = 21; }
    }
    if (needFd) {
      if (hasFd) {
        mnfd = defaultNumber(mnfd, 0, 100, undefined, 'minimumFractionDigits');
        mxfd = defaultNumber(mxfd, 0, 100, undefined, 'maximumFractionDigits');
        if (mnfd === undefined) mnfd = Math.min(mnfdDefault, mxfd);
        else if (mxfd === undefined) mxfd = Math.max(mxfdDefault, mnfd);
        else if (mnfd > mxfd) throw new RangeError('maximumFractionDigits value is out of range.');
        r.minimumFractionDigits = mnfd; r.maximumFractionDigits = mxfd;
      } else { r.minimumFractionDigits = mnfdDefault; r.maximumFractionDigits = mxfdDefault; }
    }
    if (!needSd && !needFd) {
      r.minimumFractionDigits = 0; r.maximumFractionDigits = 0; r.minimumSignificantDigits = 1; r.maximumSignificantDigits = 2;
      r.roundingType = 'more'; r.roundingPriority = 'morePrecision';
    } else if (priority === 'morePrecision') r.roundingType = 'more';
    else if (priority === 'lessPrecision') r.roundingType = 'less';
    else r.roundingType = hasSd ? 'significant' : 'fraction';
    if (increment !== 1) {
      if (r.roundingType !== 'fraction') throw new TypeError('roundingIncrement requires fraction digits rounding');
      if (r.maximumFractionDigits !== r.minimumFractionDigits) throw new RangeError('roundingIncrement requires equal minimum and maximum fraction digits');
    }
  }
  function digitConfig(r) {
    var s = ';mini=' + r.minimumIntegerDigits + ';rm=' + r.roundingMode + ';ri=' + r.roundingIncrement + ';rt=' + r.roundingType + ';tz=' + (r.trailingZeroDisplay === 'stripIfInteger' ? 'strip' : 'auto');
    if (r.minimumFractionDigits !== undefined) s += ';minf=' + r.minimumFractionDigits + ';maxf=' + r.maximumFractionDigits;
    if (r.minimumSignificantDigits !== undefined) s += ';mins=' + r.minimumSignificantDigits + ';maxs=' + r.maximumSignificantDigits;
    return s;
  }
  function parseParts(text) {
    if (text === '') return [];
    return text.split('\x1e').map(function (p) {
      var f = p.split('\x1f');
      return { type: f[0], value: f[1] };
    });
  }
  function numberRangeParts(text) {
    return text.split('\x1e').map(function (p) {
      var f = p.split('\x1f');
      return { type: f[0], value: f[1], source: f[2] === '1' ? 'startRange' : f[2] === '2' ? 'endRange' : 'shared' };
    });
  }
  function NumberFormat() {
    var locales = arguments[0], opts = arguments[1];
    var legacy = new.target === undefined && isNumberFormat(this) ? this : undefined;
    var self = new.target === undefined ? Object.create(NumberFormat.prototype) : this;
    var requested = localeList(locales);
    var o = options(opts);
    matcherOption(o);
    var nuOption = o.numberingSystem;
    if (nuOption !== undefined) { nuOption = String(nuOption); if (!typeRule.test(nuOption)) throw new RangeError('Invalid numberingSystem : ' + nuOption); nuOption = nuOption.toLowerCase(); }
    var found = resolveNumbering(requested, nuOption);
    var r = Object.assign(Object.create(null), { locale: found.locale, numberingSystem: found.numberingSystem });
    r.style = getOption(o, 'style', ['decimal', 'percent', 'currency', 'unit'], 'decimal');
    var currency = o.currency;
    if (currency !== undefined) { currency = `${currency}`; if (!/^[A-Za-z]{3}$/.test(currency)) throw new RangeError('Invalid currency code : ' + currency); }
    if (r.style === 'currency' && currency === undefined) throw new TypeError('Currency code is required with currency style.');
    var currencyDisplay = getOption(o, 'currencyDisplay', ['code', 'symbol', 'narrowSymbol', 'name'], 'symbol');
    var currencySign = getOption(o, 'currencySign', ['standard', 'accounting'], 'standard');
    var unit = o.unit;
    if (unit !== undefined) { unit = `${unit}`; if (!wellFormedUnit(unit)) throw new RangeError('Invalid unit argument for Intl.NumberFormat() \'' + unit + '\''); }
    if (r.style === 'unit' && unit === undefined) throw new TypeError('Unit is required with unit style.');
    var unitDisplay = getOption(o, 'unitDisplay', ['short', 'narrow', 'long'], 'short');
    if (r.style === 'currency') { r.currency = currency.toUpperCase(); r.currencyDisplay = currencyDisplay; r.currencySign = currencySign; }
    if (r.style === 'unit') { r.unit = unit; r.unitDisplay = unitDisplay; }
    var notation = getOption(o, 'notation', ['standard', 'scientific', 'engineering', 'compact'], 'standard');
    var mnfdDefault = 0, mxfdDefault = r.style === 'percent' ? 0 : 3;
    if (r.style === 'currency' && notation === 'standard') { var cd = Number(N.curdigits(r.currency)); mnfdDefault = cd; mxfdDefault = cd; }
    if (notation === 'compact') { mnfdDefault = 0; mxfdDefault = 0; }
    r.notation = notation;
    digitOptions(r, o, mnfdDefault, mxfdDefault, notation);
    if (notation === 'compact') r.compactDisplay = getOption(o, 'compactDisplay', ['short', 'long'], 'short');
    else getOption(o, 'compactDisplay', ['short', 'long'], 'short');
    var grouping = o.useGrouping, useGrouping = notation === 'compact' ? 'min2' : 'auto';
    if (grouping !== undefined) {
      if (grouping === true) useGrouping = 'always';
      else if (!grouping) useGrouping = false;
      else {
        var gs = String(grouping);
        if (gs !== 'true' && gs !== 'false') {
          if (gs !== 'min2' && gs !== 'auto' && gs !== 'always') throw new RangeError('Value ' + gs + ' out of range for useGrouping');
          useGrouping = gs;
        }
      }
    }
    r.useGrouping = useGrouping;
    r.signDisplay = getOption(o, 'signDisplay', ['auto', 'never', 'always', 'exceptZero', 'negative'], 'auto');
    var cfg = 'loc=' + found.data + ';nu=' + found.numberingSystem + ';style=' + r.style + ';not=' + notation + ';sign=' + r.signDisplay + ';grp=' + r.useGrouping + digitConfig(r);
    if (r.style === 'currency') cfg += ';cur=' + r.currency + ';cd=' + r.currencyDisplay + ';cs=' + r.currencySign;
    if (r.style === 'unit') cfg += ';unit=' + r.unit + ';ud=' + r.unitDisplay;
    if (notation === 'compact') cfg += ';cdisp=' + r.compactDisplay;
    apply(wmSet, nfSlots, [self, { r: r, cfg: cfg, bound: undefined }]);
    if (legacy !== undefined) {
      define(legacy, legacySymbol, { value: self });
      return legacy;
    }
    return self;
  }
  define(NumberFormat, 'prototype', { writable: false });
  var nfMethods = {
    formatToParts(x) {
      var s = slotOf(nfSlots, this, 'NumberFormat');
      return parseParts(N.nf(s.cfg, mathValue(x)));
    },
    formatRange(x, y) {
      var s = slotOf(nfSlots, this, 'NumberFormat');
      if (x === undefined || y === undefined) throw new TypeError('start and end are required');
      var a = mathValue(x), b = mathValue(y);
      if (isNaNValue(a) || isNaNValue(b)) throw new RangeError('Invalid number value');
      return join(numberRangeParts(N.nfr(s.cfg, a, b)));
    },
    formatRangeToParts(x, y) {
      var s = slotOf(nfSlots, this, 'NumberFormat');
      if (x === undefined || y === undefined) throw new TypeError('start and end are required');
      var a = mathValue(x), b = mathValue(y);
      if (isNaNValue(a) || isNaNValue(b)) throw new RangeError('Invalid number value');
      return numberRangeParts(N.nfr(s.cfg, a, b));
    },
    resolvedOptions() {
      var s = slotOf(nfSlots, this, 'NumberFormat');
      var r = s.r, out = {};
      var order = ['locale', 'numberingSystem', 'style', 'currency', 'currencyDisplay', 'currencySign', 'unit', 'unitDisplay', 'minimumIntegerDigits', 'minimumFractionDigits', 'maximumFractionDigits', 'minimumSignificantDigits', 'maximumSignificantDigits', 'useGrouping', 'notation', 'compactDisplay', 'signDisplay', 'roundingIncrement', 'roundingMode', 'roundingPriority', 'trailingZeroDisplay'];
      for (var i = 0; i < order.length; i++) if (r[order[i]] !== undefined) put(out, order[i], r[order[i]]);
      return out;
    },
  };
  function isNaNValue(text) {
    var t = String(text).trim().replace(/n$/, '');
    return t === 'NaN' || (!/^[+-]?(Infinity|(\d+\.?\d*|\.\d+)([eE][+-]?\d+)?|0[xX][0-9a-fA-F]+|0[oO][0-7]+|0[bB][01]+)$/.test(t) && t !== '');
  }
  function join(parts) {
    var out = '';
    for (var i = 0; i < parts.length; i++) out += parts[i].value;
    return out;
  }
  for (var nfKey in nfMethods) hidden(NumberFormat.prototype, nfKey, nfMethods[nfKey]);
  function boundFormat(cfg) { return (x) => N.nfs(cfg, mathValue(x)); }
  var formatGetter = Object.getOwnPropertyDescriptor({
    get format() {
      var s = slotOf(nfSlots, this, 'NumberFormat');
      if (s.bound === undefined) s.bound = boundFormat(s.cfg);
      return s.bound;
    },
  }, 'format').get;
  define(NumberFormat.prototype, 'format', { get: formatGetter, configurable: true });
  hidden(NumberFormat, 'supportedLocalesOf', supportedLocalesOf);

  // ---- dates ---------------------------------------------------------------
  var calendars = ['buddhist', 'chinese', 'coptic', 'dangi', 'ethioaa', 'ethiopic', 'gregory', 'hebrew', 'indian', 'islamic-civil', 'islamic-tbla', 'islamic-umalqura', 'iso8601', 'japanese', 'persian', 'roc'];
  var calendarAliases = { islamic: 'islamic-tbla', islamicc: 'islamic-civil', 'ethiopic-amete-alem': 'ethioaa' };
  var dateFields = ['weekday', 'era', 'year', 'month', 'day'];
  var timeFields = ['dayPeriod', 'hour', 'minute', 'second', 'fractionalSecondDigits'];
  var allFields = ['weekday', 'era', 'year', 'month', 'day', 'dayPeriod', 'hour', 'minute', 'second', 'fractionalSecondDigits', 'timeZoneName'];
  var componentValues = { weekday: ['narrow', 'short', 'long'], era: ['narrow', 'short', 'long'], year: ['2-digit', 'numeric'], month: ['2-digit', 'numeric', 'narrow', 'short', 'long'], day: ['2-digit', 'numeric'], dayPeriod: ['narrow', 'short', 'long'], hour: ['2-digit', 'numeric'], minute: ['2-digit', 'numeric'], second: ['2-digit', 'numeric'], timeZoneName: ['short', 'long', 'shortOffset', 'longOffset', 'shortGeneric', 'longGeneric'] };
  var styleDate = { full: { weekday: 'long', year: 'numeric', month: 'long', day: 'numeric' }, long: { year: 'numeric', month: 'long', day: 'numeric' }, medium: { year: 'numeric', month: 'short', day: 'numeric' }, short: { year: '2-digit', month: 'numeric', day: 'numeric' } };
  var required = { date: ['weekday', 'year', 'month', 'day'], time: timeFields, 'year-month': ['year', 'month'], 'month-day': ['month', 'day'], any: ['weekday', 'year', 'month', 'day'].concat(timeFields) };
  var defaulted = { date: ['year', 'month', 'day'], time: ['hour', 'minute', 'second'], 'year-month': ['year', 'month'], 'month-day': ['month', 'day'], all: ['year', 'month', 'day', 'hour', 'minute', 'second'] };
  var dtfSlots = new WeakMap();
  function isDateTimeFormat(o) { return apply(hasInstance, DateTimeFormat, [o]); }

  function unicodeKeys(ext) {
    var out = Object.create(null), tokens = ext.split('-x-')[0].split('-'), i = 0;
    while (i < tokens.length && tokens[i] !== 'u') i++;
    if (i === tokens.length) return out;
    for (i++; i < tokens.length && tokens[i].length > 2; i++);
    while (i < tokens.length && tokens[i].length === 2) {
      var key = tokens[i], value = [];
      for (i++; i < tokens.length && tokens[i].length > 2; i++) value.push(tokens[i]);
      if (!(key in out)) out[key] = value.join('-');
    }
    return out;
  }
  function calendarName(name) {
    if (name === undefined) return undefined;
    name = name.toLowerCase();
    name = calendarAliases[name] || name;
    return has(calendars, name) ? name : undefined;
  }
  function timeZoneOf(zoneName) {
    var offset = /^([+-])(\d\d)(?::?(\d\d))?$/.exec(zoneName);
    if (offset) {
      if (+offset[2] > 23 || +(offset[3] || 0) > 59) throw new RangeError('Invalid time zone specified: ' + zoneName);
      return (offset[1] === '-' && +offset[2] === 0 && +(offset[3] || 0) === 0 ? '+' : offset[1]) + offset[2] + ':' + (offset[3] || '00');
    }
    if (/^[+-]/.test(zoneName)) throw new RangeError('Invalid time zone specified: ' + zoneName);
    if (/^(utc|etc\/utc|etc\/gmt|gmt)$/i.test(zoneName)) return { utc: 'UTC', 'etc/utc': 'Etc/UTC', 'etc/gmt': 'Etc/GMT', gmt: 'GMT' }[zoneName.toLowerCase()];
    var known = natives.zoneId(zoneName);
    if (known !== undefined) return known;
    if (zoneName !== zone.name() && zone.offset(zoneName, 0) === undefined && !/^[A-Za-z_]+(\/[A-Za-z_+\-0-9]+)+$/.test(zoneName)) throw new RangeError('Invalid time zone specified: ' + zoneName);
    return zoneName;
  }
  function fixedOffset(zoneName) {
    var fixed = /^([+-])(\d\d):(\d\d)$/.exec(zoneName);
    return fixed ? (fixed[1] === '-' ? -1 : 1) * (+fixed[2] * 60 + +fixed[3]) * 60000 : undefined;
  }
  function offsetOf(zoneName, t) {
    var fixed = /^([+-])(\d\d):(\d\d)$/.exec(zoneName);
    if (fixed) return (fixed[1] === '-' ? -1 : 1) * (+fixed[2] * 60 + +fixed[3]) * 60000;
    var known = natives.offset(zoneName, t);
    return known !== undefined ? known : zone.offset(zoneName, t) || 0;
  }
  function put(o, k, v) { define(o, k, { value: v, writable: true, enumerable: true, configurable: true }); }
  function setup(locales, opts, need, defaults, zoneOverride) {
    var requested = localeList(locales);
    var o = options(opts);
    matcherOption(o);
    var calendarOption = o.calendar;
    if (calendarOption !== undefined) calendarOption = String(calendarOption);
    if (calendarOption !== undefined && !typeRule.test(calendarOption)) throw new RangeError('Invalid calendar : ' + calendarOption);
    var found = resolveNumbering(requested, numberingOption(o));
    var hour12 = o.hour12;
    if (hour12 !== undefined) hour12 = Boolean(hour12);
    var hourCycle = getOption(o, 'hourCycle', ['h11', 'h12', 'h23', 'h24'], undefined);
    var keys = unicodeKeys(found.ext);
    var data = found.data;
    var r = Object.create(null);
    r.numberingSystem = found.numberingSystem;
    var optionCalendar = calendarName(calendarOption), extCalendar = calendarName(keys.ca);
    r.calendar = optionCalendar || extCalendar || N.dget(data, 'gregory', 'dcal') || 'gregory';
    var calendarKept = optionCalendar === undefined ? extCalendar !== undefined && calendarAliases[keys.ca] === undefined : keys.ca !== undefined && calendarName(keys.ca) === optionCalendar && calendarAliases[keys.ca] === undefined && optionCalendar === keys.ca;
    var hcDefault = N.dget(data, 'gregory', 'hc') || 'h23';
    var hc12 = N.dget(data, 'gregory', 'hc12') || 'h12';
    var extHour = has(['h11', 'h12', 'h23', 'h24'], keys.hc) ? keys.hc : undefined;
    var cycle = hour12 !== undefined ? (hour12 ? hc12 : 'h23') : hourCycle !== undefined ? hourCycle : extHour !== undefined ? extHour : hcDefault;
    var hourKept = extHour !== undefined && hour12 === undefined && (hourCycle === undefined || hourCycle === extHour);
    var nuKept = found.locale !== data && found.locale.indexOf('-u-nu-') > 0;
    r.locale = data;
    var ext = (calendarKept ? '-ca-' + r.calendar : '') + (hourKept ? '-hc-' + cycle : '') + (nuKept ? '-nu-' + found.numberingSystem : '');
    if (ext !== '') r.locale += '-u' + ext;
    var zoneName;
    var zoneOption = o.timeZone;
    if (zoneOption === undefined) zoneName = zoneOverride === undefined ? zone.name() : zoneOverride;
    else if (zoneOverride !== undefined) throw new TypeError('timeZone is not allowed here');
    else zoneName = String(zoneOption);
    r.timeZone = timeZoneOf(zoneName);
    var explicit = Object.create(null);
    var named = false;
    for (var i = 0; i < allFields.length; i++) {
      var key = allFields[i];
      var value = key === 'fractionalSecondDigits' ? getNumber(o, key, 1, 3, undefined) : getOption(o, key, componentValues[key], undefined);
      explicit[key] = value;
      if (value !== undefined) named = true;
    }
    getOption(o, 'formatMatcher', ['basic', 'best fit'], 'best fit');
    r.dateStyle = getOption(o, 'dateStyle', ['full', 'long', 'medium', 'short'], undefined);
    r.timeStyle = getOption(o, 'timeStyle', ['full', 'long', 'medium', 'short'], undefined);
    var styled = r.dateStyle !== undefined || r.timeStyle !== undefined;
    if (styled) {
      if (named) throw new TypeError("Can't set option with dateStyle or timeStyle");
      if (need === 'date' && r.timeStyle !== undefined) throw new TypeError('timeStyle is not allowed here');
      if (need === 'time' && r.dateStyle !== undefined) throw new TypeError('dateStyle is not allowed here');
    } else {
      var present = false;
      required[need === 'time' ? 'time' : need === 'date' ? 'date' : 'any'].forEach(function (field) { if (explicit[field] !== undefined) present = true; });
      for (var j = 0; j < allFields.length; j++) if (explicit[allFields[j]] !== undefined) r[allFields[j]] = explicit[allFields[j]];
      if (!present) defaulted[defaults === 'time' ? 'time' : defaults === 'date' ? 'date' : 'all'].forEach(function (field) { r[field] = 'numeric'; });
    }
    var hourShown = r.hour !== undefined || r.timeStyle !== undefined;
    return { r: r, data: data, calendar: r.calendar, nu: found.numberingSystem, cycle: cycle, hourShown: hourShown, explicit: explicit, zoned: zoneOverride !== undefined, styled: styled, bound: undefined, what: 'DateTimeFormat' };
  }
  function allowing(base, allowed) {
    var adjusted = Object.create(null);
    for (var key in base) if (has(allowed, key)) adjusted[key] = base[key];
    return adjusted;
  }
  function pick(explicit, need, defaults, inherit) {
    var f = Object.create(null);
    if (inherit === 'all') for (var key in explicit) if (explicit[key] !== undefined) f[key] = explicit[key];
    if (need === 'date' || need === 'year-month' || need === 'any') f.era = explicit.era;
    var any = required.any.some(function (field) { return explicit[field] !== undefined; });
    var missing = true;
    required[need].forEach(function (field) { if (explicit[field] !== undefined) { f[field] = explicit[field]; missing = false; } });
    if (missing) {
      if (any && inherit === 'relevant') return null;
      defaulted[defaults === 'zoned' ? 'all' : defaults].forEach(function (field) { f[field] = 'numeric'; });
      if (defaults === 'zoned' && f.timeZoneName === undefined) f.timeZoneName = 'short';
    }
    return f;
  }
  var kinds = {
    date: ['date', 'date', 'relevant', dateFields],
    yearMonth: ['year-month', 'year-month', 'relevant', ['era', 'year', 'month']],
    monthDay: ['month-day', 'month-day', 'relevant', ['month', 'day']],
    time: ['time', 'time', 'relevant', timeFields],
    dateTime: ['any', 'all', 'relevant', dateFields.concat(timeFields)],
    instant: ['any', 'all', 'all', null],
  };
  function fieldsFor(s, kind) {
    var r = s.r, spec = kinds[kind];
    if (s.styled) {
      if (kind === 'yearMonth' || kind === 'monthDay') {
        if (r.dateStyle === undefined) return null;
        return allowing(styleDate[r.dateStyle], spec[3]);
      }
      if (kind === 'time' ? r.timeStyle === undefined : (kind === 'date' && r.dateStyle === undefined)) return null;
      return {};
    }
    return pick(s.explicit, spec[0], s.zoned && kind === 'instant' ? 'zoned' : spec[1], spec[2]);
  }
  function clip(t) {
    if (!isFinite(t) || Math.abs(t) > 8.64e15) throw new RangeError('Invalid time value');
    return Math.trunc(t) + 0;
  }
  function handle(s, x) {
    var raw = typeof x === 'object' && x !== null ? natives.info(x) : undefined;
    if (raw === undefined) return { f: undefined, ms: clip(Number(x)), plain: false, kind: 'general' };
    var info = raw.split(';');
    var kind = info[0], calendar = info[1];
    if (kind === 'zoned') throw new TypeError('ZonedDateTime cannot be formatted by Intl.DateTimeFormat');
    var mine = s.calendar;
    if (kind === 'yearMonth' || kind === 'monthDay' ? calendar !== mine : calendar !== 'iso8601' && calendar !== '' && calendar !== mine) throw new RangeError('calendar mismatch');
    var f = fieldsFor(s, kind);
    if (f === null) throw new TypeError('Temporal object has nothing to show with these options');
    return { f: f, ms: +info[2], plain: kind !== 'instant', kind: kind };
  }
  function configOf(s, record) {
    var r = s.r, text = 'loc=' + s.data + ';cal=' + s.calendar + ';nu=' + s.nu + ';hc=' + s.cycle + ';tz=' + r.timeZone;
    var kind = record.kind;
    var fields = record.f;
    if (s.styled && (kind === 'general' || kind === 'instant' || kind === 'dateTime' || kind === 'date' || kind === 'time')) {
      var wantsTime = kind !== 'date' && r.timeStyle !== undefined, wantsDate = kind !== 'time' && r.dateStyle !== undefined;
      if (wantsDate) text += ';ds=' + r.dateStyle;
      if (wantsTime) text += ';ts=' + (record.plain && (r.timeStyle === 'full' || r.timeStyle === 'long') ? 'medium' : r.timeStyle);
      return text;
    }
    if (fields === undefined) fields = r;
    for (var i = 0; i < allFields.length; i++) if (fields[allFields[i]] !== undefined) text += ';' + (allFields[i] === 'fractionalSecondDigits' ? 'fsd' : allFields[i] === 'timeZoneName' ? 'tzn' : allFields[i]) + '=' + fields[allFields[i]];
    return text;
  }
  function renderParts(s, record, ms) {
    var offset = record.plain ? 0 : offsetOf(s.r.timeZone, ms);
    return N.dtf(configOf(s, record), String(ms), String(offset));
  }
  function formattable(date) { return date === undefined ? Date.now() : typeof date === 'object' && date !== null && natives.info(date) !== undefined ? date : Number(date); }
  function dateText(s, date) { return plain(renderTo(s, date)); }
  function patternWidths(pattern) {
    var seen = Object.create(null), re = /'(?:[^']|'')*'|([A-Za-z])\1*/g, m;
    while ((m = re.exec(pattern)) !== null) if (m[1] !== undefined) {
      var letter = m[1] === 'L' ? 'M' : m[1] === 'c' ? 'E' : m[1] === 'H' || m[1] === 'K' || m[1] === 'k' ? 'h' : m[1];
      if (seen[letter] === undefined || m[0].length > seen[letter]) seen[letter] = m[0].length;
    }
    return seen;
  }
  function resolvedWidth(name, requested, widths) {
    var letter = { year: 'y', month: 'M', day: 'd', hour: 'h', minute: 'm', second: 's' }[name];
    var n = letter === undefined ? undefined : widths[letter];
    if (n === undefined) return requested;
    if (name === 'month') return ['numeric', '2-digit', 'short', 'long', 'narrow'][Math.min(n, 5) - 1];
    return n >= 2 ? '2-digit' : 'numeric';
  }
  function DateTimeFormat() {
    var legacy = new.target === undefined && this !== undefined && this !== null && isDateTimeFormat(this) ? this : undefined;
    var self = new.target === undefined ? Object.create(DateTimeFormat.prototype) : this;
    var s = setup(arguments[0], arguments[1], 'any', 'date');
    apply(wmSet, dtfSlots, [self, s]);
    if (legacy !== undefined) {
      define(legacy, legacySymbol, { value: self, writable: false, enumerable: false, configurable: false });
      return legacy;
    }
    return self;
  }
  define(DateTimeFormat, 'prototype', { writable: false });
  function renderTo(s, date) {
    var record = handle(s, formattable(date));
    return renderParts(s, record, record.ms);
  }
  function formatMs(s, ms) {
    if (s.cfg === undefined) { s.cfg = configOf(s, { f: undefined, kind: 'general' }); s.fixed = fixedOffset(s.r.timeZone); }
    return N.dtt(s.cfg, String(ms), String(s.fixed !== undefined ? s.fixed : offsetOf(s.r.timeZone, ms)));
  }
  var formatDescriptor = Object.getOwnPropertyDescriptor({
    get format() {
      var s = slotOf(dtfSlots, this, 'DateTimeFormat');
      if (s.bound === undefined) s.bound = (date) => {
        if (typeof date === 'object' && date !== null) return plain(renderTo(s, date));
        return formatMs(s, clip(date === undefined ? Date.now() : Number(date)));
      };
      return s.bound;
    },
  }, 'format');
  define(DateTimeFormat.prototype, 'format', { get: formatDescriptor.get, configurable: true });
  function temporalKind(value) {
    var raw = typeof value === 'object' && value !== null ? natives.info(value) : undefined;
    return raw === undefined ? undefined : raw.slice(0, raw.indexOf(';'));
  }
  function rangeRecords(s, a, b) {
    if (a === undefined || b === undefined) throw new TypeError('Start and end dates are required');
    var x = formattable(a), y = formattable(b);
    var kx = temporalKind(x), ky = temporalKind(y);
    if ((kx !== undefined || ky !== undefined) && kx !== ky) throw new TypeError('Start and end must be the same Temporal type');
    if (kx === undefined) { clip(x); clip(y); }
    return [handle(s, x), handle(s, y)];
  }
  function rangeText(s, a, b) {
    var records = rangeRecords(s, a, b);
    var offsets = [records[0].plain ? 0 : offsetOf(s.r.timeZone, records[0].ms), records[1].plain ? 0 : offsetOf(s.r.timeZone, records[1].ms)];
    return N.dtr(configOf(s, records[0]), String(records[0].ms), String(offsets[0]), String(records[1].ms), String(offsets[1]));
  }
  var sources = ['shared', 'startRange', 'endRange'];
  defineMethods(DateTimeFormat.prototype, {
    formatToParts(date) {
      var s = slotOf(dtfSlots, this, 'DateTimeFormat');
      return partList(renderTo(s, date), noUnit);
    },
    formatRange(a, b) { return plain(rangeText(slotOf(dtfSlots, this, 'DateTimeFormat'), a, b)); },
    formatRangeToParts(a, b) {
      var text = rangeText(slotOf(dtfSlots, this, 'DateTimeFormat'), a, b);
      var out = [], list = text.split('\x1e');
      for (var i = 0; i < list.length; i++) {
        var f = list[i].split('\x1f');
        append(out, { type: f[0], value: f[1], source: sources[f[2]] });
      }
      return out;
    },
    resolvedOptions() {
      var s = slotOf(dtfSlots, this, 'DateTimeFormat'), r = s.r, out = {};
      put(out, 'locale', r.locale);
      put(out, 'calendar', r.calendar);
      put(out, 'numberingSystem', r.numberingSystem);
      put(out, 'timeZone', r.timeZone);
      if (s.hourShown) { put(out, 'hourCycle', s.cycle); put(out, 'hour12', s.cycle === 'h11' || s.cycle === 'h12'); }
      var names = allFields.concat(['dateStyle', 'timeStyle']);
      var widths = s.styled ? undefined : patternWidths(N.dtp(configOf(s, { f: undefined, kind: 'general' })));
      for (var i = 0; i < names.length; i++) if (r[names[i]] !== undefined) put(out, names[i], widths === undefined ? r[names[i]] : resolvedWidth(names[i], r[names[i]], widths));
      return out;
    },
  });
  hidden(DateTimeFormat, 'supportedLocalesOf', supportedLocalesOf);
  natives.format = function (value, locales, opts) {
    var info = natives.info(value).split(';');
    var kind = info[0];
    if (kind === 'duration') return new DurationFormat(locales, opts).format(value);
    var spec = { date: ['date', 'date'], dateTime: ['any', 'all'], instant: ['any', 'all'], monthDay: ['date', 'date'], yearMonth: ['date', 'date'], time: ['time', 'time'], zoned: ['any', 'all'] }[kind];
    var s = setup(locales, opts, spec[0], spec[1], kind === 'zoned' ? info[3] : undefined);
    if (kind !== 'zoned') return dateText(s, value);
    if (info[1] !== 'iso8601' && info[1] !== s.calendar) throw new RangeError('calendar mismatch');
    var record = { f: fieldsFor(s, 'instant'), ms: +info[2], plain: false, kind: 'instant' };
    return plain(renderParts(s, record, record.ms));
  };

  // ---- collation -----------------------------------------------------------
  var collSlots = new WeakMap();
  function isCollator(o) { return apply(hasInstance, Collator, [o]); }
  function Collator() {
    var self = new.target === undefined ? Object.create(Collator.prototype) : this;
    var requested = localeList(arguments[0]);
    var o = options(arguments[1]);
    var usage = getOption(o, 'usage', ['sort', 'search'], 'sort');
    matcherOption(o);
    var collationOption = o.collation;
    if (collationOption !== undefined) {
      collationOption = String(collationOption);
      if (!typeRule.test(collationOption)) throw new RangeError('Invalid collation : ' + collationOption);
      collationOption = collationOption.toLowerCase();
    }
    var numericOption = o.numeric;
    if (numericOption !== undefined) numericOption = Boolean(numericOption);
    var caseFirstOption = getOption(o, 'caseFirst', ['upper', 'lower', 'false'], undefined);
    var found = resolveNumbering(requested, undefined);
    var keys = unicodeKeys(found.ext);
    var lang = language(found.data);
    var listed = N.info(found.data, 'collations').split(',');
    var collation = 'default', kept = '';
    if (keys.co !== undefined && keys.co !== 'standard' && keys.co !== 'search' && has(listed, keys.co)) { collation = keys.co; kept += '-co-' + keys.co; }
    if (collationOption !== undefined && collationOption !== 'standard' && collationOption !== 'search' && has(listed, collationOption) && collationOption !== collation) { collation = collationOption; kept = kept.replace(/-co-[a-z0-9]+/, ''); }
    var numeric = false, numericKept = '';
    if (keys.kn !== undefined && (keys.kn === '' || keys.kn === 'true' || keys.kn === 'false')) { numeric = keys.kn !== 'false'; numericKept = keys.kn === 'false' ? '-kn-false' : '-kn'; }
    if (numericOption !== undefined && numericOption !== numeric) { numeric = numericOption; numericKept = ''; }
    var caseFirst = 'false', caseKept = '';
    if (keys.kf !== undefined && has(['upper', 'lower', 'false'], keys.kf)) { caseFirst = keys.kf; caseKept = '-kf-' + keys.kf; }
    if (caseFirstOption !== undefined && caseFirstOption !== caseFirst) { caseFirst = caseFirstOption; caseKept = ''; }
    var sensitivity = getOption(o, 'sensitivity', ['base', 'accent', 'case', 'variant'], 'variant');
    var punctuation = o.ignorePunctuation;
    punctuation = punctuation === undefined ? language(found.data) === 'th' : Boolean(punctuation);
    var r = Object.create(null);
    r.locale = found.data + (kept + caseKept + numericKept !== '' ? '-u' + kept + caseKept + numericKept : '');
    r.usage = usage; r.sensitivity = sensitivity; r.ignorePunctuation = punctuation; r.collation = collation; r.numeric = numeric; r.caseFirst = caseFirst;
    var cfg = 'loc=' + found.data + ';sens=' + sensitivity + ';ip=' + punctuation + ';num=' + numeric + ';cf=' + caseFirst + ';co=' + (usage === 'search' && lang === 'de' ? 'phonebk' : collation);
    apply(wmSet, collSlots, [self, { r: r, cfg: cfg, bound: undefined }]);
    return self;
  }
  define(Collator, 'prototype', { writable: false });
  var lastCollator = {}, lastCompare;
  var collatorCompare = Object.getOwnPropertyDescriptor({
    get compare() {
      if (this === lastCollator) return lastCompare;
      var s = slotOf(collSlots, this, 'Collator');
      if (s.bound === undefined) s.bound = (x, y) => N.coll(s.cfg, typeof x === 'string' ? x : `${x}`, typeof y === 'string' ? y : `${y}`);
      lastCollator = this;
      return lastCompare = s.bound;
    },
  }, 'compare').get;
  define(Collator.prototype, 'compare', { get: collatorCompare, configurable: true });
  defineMethods(Collator.prototype, {
    resolvedOptions() { return copy(slotOf(collSlots, this, 'Collator').r); },
  });
  hidden(Collator, 'supportedLocalesOf', supportedLocalesOf);
  var defaultCfg;
  hidden(String.prototype, 'localeCompare', { localeCompare(that, locales, opts) {
    if (this === undefined || this === null) throw new TypeError('String.prototype.localeCompare called on null or undefined');
    if (locales === undefined && opts === undefined) {
      if (defaultCfg === undefined) defaultCfg = slotOf(collSlots, new Collator(), 'Collator').cfg;
      return N.coll(defaultCfg, typeof this === 'string' ? this : `${this}`, typeof that === 'string' ? that : `${that}`);
    }
    return new Collator(locales, opts).compare(this, that);
  } }.localeCompare);
  define(String.prototype.localeCompare, 'length', { value: 1, configurable: true });

  function PluralRules() {
    if (new.target === undefined) throw new TypeError("Constructor Intl.PluralRules requires 'new'");
    var self = this;
    var requested = localeList(arguments[0]);
    var o = options(arguments[1]);
    matcherOption(o);
    var r = Object.assign(Object.create(null), { locale: splitExtension(resolveData(requested)).base });
    r.type = getOption(o, 'type', ['cardinal', 'ordinal'], 'cardinal');
    r.notation = getOption(o, 'notation', ['standard', 'scientific', 'engineering', 'compact'], 'standard');
    r.compactDisplay = getOption(o, 'compactDisplay', ['short', 'long'], 'short');
    digitOptions(r, o, 0, r.notation === 'compact' ? 0 : 3, r.notation);
    var cfg = 'loc=' + r.locale + ';nu=latn;style=decimal;not=' + r.notation + ';sign=auto;grp=false;cdisp=' + r.compactDisplay + digitConfig(r);
    apply(wmSet, prSlots, [self, { r: r, cfg: cfg }]);
    return self;
  }
  define(PluralRules, 'prototype', { writable: false });
  var prMethods = {
    select(n) {
      var s = slotOf(prSlots, this, 'PluralRules');
      return N.pluralSelect(s.cfg, mathValue(n), s.r.type);
    },
    selectRange(start, end) {
      var s = slotOf(prSlots, this, 'PluralRules');
      if (start === undefined || end === undefined) throw new TypeError('start and end are required');
      var x = mathValue(start), y = mathValue(end);
      if (x === 'NaN' || y === 'NaN') throw new RangeError('Invalid number value');
      return N.pluralSelect(s.cfg, y, s.r.type);
    },
    resolvedOptions() {
      var s = slotOf(prSlots, this, 'PluralRules');
      var r = s.r, out = {};
      var order = ['locale', 'type', 'notation', r.notation === 'compact' ? 'compactDisplay' : '', 'minimumIntegerDigits', 'minimumFractionDigits', 'maximumFractionDigits', 'minimumSignificantDigits', 'maximumSignificantDigits'];
      for (var i = 0; i < order.length; i++) if (r[order[i]] !== undefined) put(out, order[i], r[order[i]]);
      put(out, 'pluralCategories', N.pluralCategories(language(r.locale), r.type).split(','));
      put(out, 'roundingIncrement', r.roundingIncrement);
      put(out, 'roundingMode', r.roundingMode);
      put(out, 'roundingPriority', r.roundingPriority);
      put(out, 'trailingZeroDisplay', r.trailingZeroDisplay);
      return out;
    },
  };
  for (var prKey in prMethods) hidden(PluralRules.prototype, prKey, prMethods[prKey]);
  hidden(PluralRules, 'supportedLocalesOf', supportedLocalesOf);

  var slots = new WeakMap();
  function slotFor(o, what) {
    var s = (typeof o === 'object' && o !== null) || typeof o === 'function' ? apply(wmGet, slots, [o]) : undefined;
    if (s === undefined || s.what !== what) throw new TypeError('Method called on incompatible receiver: not an Intl.' + what);
    return s;
  }
  function optionsObject(value) {
    if (value === undefined) return Object.create(null);
    if ((typeof value === 'object' && value !== null) || typeof value === 'function') return value;
    throw new TypeError('Options must be an object');
  }
  function instance(self, ctor) {
    var proto = Object.getPrototypeOf(self);
    return proto !== null && proto !== ctor.prototype && Object.getPrototypeOf(proto) === null ? Object.create(ctor.prototype) : self;
  }
  function construct(self, ctor, what, data) {
    self = instance(self, ctor);
    data.what = what;
    apply(wmSet, slots, [self, data]);
    return self;
  }
  function plain(text, items) {
    var out = '', k = 0;
    if (text === '') return out;
    for (var i = 0, list = text.split('\x1e'); i < list.length; i++) {
      var f = list[i].split('\x1f');
      out += f[0] === 'element' && items ? items[k++] : f[1];
    }
    return out;
  }
  function partList(text, unitOf, items) {
    var out = [], k = 0;
    if (text === '') return out;
    for (var i = 0, list = text.split('\x1e'); i < list.length; i++) {
      var f = list[i].split('\x1f'), part = { type: f[0], value: f[0] === 'element' && items ? items[k++] : f[1] };
      var unit = unitOf(f);
      if (unit !== undefined) part.unit = unit;
      append(out, part);
    }
    return out;
  }
  function copy(r) {
    var out = {};
    for (var key in r) put(out, key, r[key]);
    return out;
  }
  function noUnit() { return undefined; }
  function defineMethods(proto, methods) {
    for (var key in methods) hidden(proto, key, methods[key]);
  }

  var relativeUnits = ['year', 'quarter', 'month', 'week', 'day', 'hour', 'minute', 'second'];
  function RelativeTimeFormat() {
    if (new.target === undefined) throw new TypeError("Constructor Intl.RelativeTimeFormat requires 'new'");
    var requested = localeList(arguments[0]);
    var o = options(arguments[1]);
    matcherOption(o);
    var found = resolveNumbering(requested, numberingOption(o));
    var r = Object.assign(Object.create(null), { locale: found.locale });
    r.style = getOption(o, 'style', ['long', 'short', 'narrow'], 'long');
    r.numeric = getOption(o, 'numeric', ['always', 'auto'], 'always');
    r.numberingSystem = found.numberingSystem;
    return construct(this, RelativeTimeFormat, 'RelativeTimeFormat', { r: r, cfg: 'loc=' + found.data + ';nu=' + found.numberingSystem });
  }
  define(RelativeTimeFormat, 'prototype', { writable: false });
  function relativeText(s, value, unit) {
    value = Number(value);
    unit = `${unit}`;
    if (!isFinite(value)) throw new RangeError('Invalid value argument for format()');
    var singular = unit.charAt(unit.length - 1) === 's' ? unit.slice(0, -1) : unit;
    if (relativeUnits.indexOf(singular) < 0) throw new RangeError("Invalid unit argument for format() '" + unit + "'");
    var auto = s.r.numeric === 'auto' && value === Math.trunc(value) && value >= -2 && value <= 2 ? String(value) : '';
    return { text: N.rtf(s.cfg, s.r.style, singular, value === 0 && 1 / value < 0 ? '-0' : String(value), auto), unit: singular, auto: auto !== '' };
  }
  defineMethods(RelativeTimeFormat.prototype, {
    format(value, unit) {
      var s = slotFor(this, 'RelativeTimeFormat');
      return plain(relativeText(s, value, unit).text);
    },
    formatToParts(value, unit) {
      var s = slotFor(this, 'RelativeTimeFormat');
      var done = relativeText(s, value, unit);
      return partList(done.text, function (f) { return f[0] === 'literal' ? undefined : done.unit; });
    },
    resolvedOptions() { return copy(slotFor(this, 'RelativeTimeFormat').r); },
  });
  hidden(RelativeTimeFormat, 'supportedLocalesOf', supportedLocalesOf);

  function ListFormat() {
    if (new.target === undefined) throw new TypeError("Constructor Intl.ListFormat requires 'new'");
    var requested = localeList(arguments[0]);
    var o = optionsObject(arguments[1]);
    matcherOption(o);
    var r = Object.assign(Object.create(null), { locale: splitExtension(resolveData(requested)).base });
    r.type = getOption(o, 'type', ['conjunction', 'disjunction', 'unit'], 'conjunction');
    r.style = getOption(o, 'style', ['long', 'short', 'narrow'], 'long');
    return construct(this, ListFormat, 'ListFormat', { r: r, args: [r.locale, r.type, r.style] });
  }
  define(ListFormat, 'prototype', { writable: false });
  function listItems(list) {
    var items = [];
    if (list !== undefined) {
      for (var item of list) {
        if (typeof item !== 'string') throw new TypeError('Iterable yielded ' + String(typeof item === 'symbol' ? 'a symbol' : item) + ' which is not a string');
        append(items, item);
      }
    }
    return items;
  }
  function listText(s, items) { return items.length ? apply(N.list, N, s.args.concat(items)) : ''; }
  defineMethods(ListFormat.prototype, {
    format(list) {
      var s = slotFor(this, 'ListFormat'), items = listItems(list);
      return plain(listText(s, items), items);
    },
    formatToParts(list) {
      var s = slotFor(this, 'ListFormat'), items = listItems(list);
      return partList(listText(s, items), noUnit, items);
    },
    resolvedOptions() { return copy(slotFor(this, 'ListFormat').r); },
  });
  hidden(ListFormat, 'supportedLocalesOf', supportedLocalesOf);

  var durationUnits = ['years', 'months', 'weeks', 'days', 'hours', 'minutes', 'seconds', 'milliseconds', 'microseconds', 'nanoseconds'];
  var durationStyles = [['long', 'short', 'narrow'], ['long', 'short', 'narrow', 'numeric', '2-digit'], ['long', 'short', 'narrow', 'numeric']];
  var digitalBase = ['short', 'short', 'short', 'short', 'numeric', '2-digit', '2-digit', 'numeric', 'numeric', 'numeric'];
  function DurationFormat() {
    if (new.target === undefined) throw new TypeError("Constructor Intl.DurationFormat requires 'new'");
    var requested = localeList(arguments[0]);
    var o = optionsObject(arguments[1]);
    matcherOption(o);
    var found = resolveNumbering(requested, numberingOption(o));
    var r = Object.assign(Object.create(null), { locale: resolveKnown(requested, found.data) + found.locale.slice(found.data.length), numberingSystem: found.numberingSystem });
    var base = getOption(o, 'style', ['long', 'short', 'narrow', 'digital'], 'short');
    r.style = base;
    var previous = '', units = [];
    for (var i = 0; i < 10; i++) {
      var allowed = durationStyles[i < 4 ? 0 : i < 7 ? 1 : 2];
      var unit = durationUnits[i];
      var style = getOption(o, unit, allowed, undefined), display = 'always';
      if (style === undefined) {
        if (base === 'digital') {
          if (i < 4 || i > 6) display = 'auto';
          style = digitalBase[i];
        } else if (previous === 'numeric' || previous === '2-digit') {
          if (i !== 5 && i !== 6) display = 'auto';
          style = 'numeric';
        } else {
          display = 'auto';
          style = base;
        }
      }
      if (style === 'numeric' && i > 6) display = 'auto';
      display = getOption(o, unit + 'Display', ['auto', 'always'], display);
      if (display === 'always' && style === 'numeric' && i > 6) throw new RangeError('Invalid ' + unit + 'Display option');
      if ((previous === 'numeric' || previous === '2-digit') && style !== 'numeric' && style !== '2-digit') throw new RangeError('Invalid ' + unit + ' option');
      if ((i === 5 || i === 6) && (previous === 'numeric' || previous === '2-digit')) style = '2-digit';
      put(r, unit, style);
      put(r, unit + 'Display', display);
      append(units, style + '/' + (display === 'auto' ? 'a' : 'w'));
      previous = style === 'numeric' || style === '2-digit' ? style : '';
    }
    var digits = getNumber(o, 'fractionalDigits', 0, 9, undefined);
    if (digits !== undefined) put(r, 'fractionalDigits', digits);
    return construct(this, DurationFormat, 'DurationFormat', { r: r, cfg: 'loc=' + found.data + ';nu=' + found.numberingSystem + ';st=' + base + (digits === undefined ? '' : ';fd=' + digits) + ';u=' + units.join(',') });
  }
  define(DurationFormat, 'prototype', { writable: false });
  function durationValues(input) {
    var values = [], any = false;
    if (typeof input === 'string') input = Temporal.Duration.from(input);
    else if (typeof input !== 'object' || input === null) throw new TypeError('Duration must be an object or string');
    var known = natives.info(input);
    if (known !== undefined && known.split(';')[0] === 'duration') {
      values = known.split(';')[2].split(',');
      any = true;
    } else {
      for (var i = 0; i < 10; i++) {
        var value = input[durationUnits[i]];
        if (value === undefined) { append(values, '0'); continue; }
        value = Number(value);
        if (!isFinite(value) || value !== Math.trunc(value)) throw new RangeError('Duration field ' + durationUnits[i] + ' must be an integer');
        any = true;
        append(values, String(BigInt(value)));
      }
    }
    if (!any) throw new TypeError('Duration needs at least one field');
    var sign = 0;
    for (var j = 0; j < 10; j++) {
      var v = BigInt(values[j]);
      if (v !== 0n) {
        var s = v < 0n ? -1 : 1;
        if (sign !== 0 && sign !== s) throw new RangeError('Duration fields must share a sign');
        sign = s;
      }
    }
    var abs = function (k) { var v = BigInt(values[k]); return v < 0n ? -v : v; };
    if (abs(0) >= 4294967296n || abs(1) >= 4294967296n || abs(2) >= 4294967296n) throw new RangeError('Duration field out of range');
    var ns = abs(3) * 86400000000000n + abs(4) * 3600000000000n + abs(5) * 60000000000n + abs(6) * 1000000000n + abs(7) * 1000000n + abs(8) * 1000n + abs(9);
    if (ns >= 9007199254740992000000000n) throw new RangeError('Duration out of range');
    return values.join(',');
  }
  function durationText(self, input) {
    var s = slotFor(self, 'DurationFormat');
    return N.dur(s.cfg, durationValues(input));
  }
  defineMethods(DurationFormat.prototype, {
    format(duration) { return plain(durationText(this, duration)); },
    formatToParts(duration) {
      return partList(durationText(this, duration), function (f) { return f[2] === '0' ? undefined : durationUnits[f[2].charCodeAt(0) - 49].slice(0, -1); });
    },
    resolvedOptions() { return copy(slotFor(this, 'DurationFormat').r); },
  });
  hidden(DurationFormat, 'supportedLocalesOf', supportedKnown);

  // ---- locales, segments, names -------------------------------------------
  var typeSyntax = /^[a-z0-9]{3,8}(-[a-z0-9]{3,8})*$/i;
  var weekdays = { '0': 'sun', '1': 'mon', '2': 'tue', '3': 'wed', '4': 'thu', '5': 'fri', '6': 'sat', '7': 'sun' };
  function typeOption(o, name, allowed) {
    var value = o[name];
    if (value === undefined) return undefined;
    value = String(value);
    if (allowed ? allowed.indexOf(value) < 0 : !typeSyntax.test(value)) throw new RangeError('Value ' + value + ' out of range for ' + name);
    return value;
  }
  function text_(value) { return value === undefined ? undefined : String(value); }
  function numbers(text) { return text === '' ? [] : text.split(',').map(Number); }
  function listOf(text) { return text === undefined || text === '' ? [] : text.split(','); }
  function sorted(text) { return listOf(text).sort(); }
  class Locale {
    #tag;
    static { isLocale = function (o) { return typeof o === 'object' && o !== null && #tag in o; }; tagOf = function (o) { return o.#tag; }; }
    constructor(tag, ...rest) {
      if (typeof tag !== 'string' && (typeof tag !== 'object' || tag === null) && typeof tag !== 'function') throw new TypeError('First argument to Intl.Locale constructor must be a string or Locale object');
      var text = isLocale(tag) ? tag.#tag : String(tag);
      var o = options(rest[0]);
      var language = text_(o.language), script = text_(o.script), region = text_(o.region), variants = text_(o.variants);
      var calendar = typeOption(o, 'calendar');
      var collation = typeOption(o, 'collation');
      var fw = o.firstDayOfWeek;
      if (fw !== undefined) {
        fw = String(fw);
        if (Object.prototype.hasOwnProperty.call(weekdays, fw)) fw = weekdays[fw];
        if (!typeSyntax.test(fw)) throw new RangeError('Value ' + fw + ' out of range for firstDayOfWeek');
      }
      var hc = typeOption(o, 'hourCycle', ['h11', 'h12', 'h23', 'h24']);
      var kf = typeOption(o, 'caseFirst', ['upper', 'lower', 'false']);
      var kn = o.numeric;
      kn = kn === undefined ? undefined : String(Boolean(kn));
      var nu = typeOption(o, 'numberingSystem');
      var made = N.make(text, language, script, region, variants, calendar, collation, fw, hc, kf, kn, nu);
      if (made === undefined) throw new RangeError('Incorrect locale information provided');
      this.#tag = made;
    }
    get baseName() { return N.part(this.#tag, 'baseName'); }
    get calendar() { return N.part(this.#tag, 'calendar'); }
    get caseFirst() { return N.part(this.#tag, 'caseFirst'); }
    get collation() { return N.part(this.#tag, 'collation'); }
    get firstDayOfWeek() { return N.part(this.#tag, 'firstDayOfWeek'); }
    get hourCycle() { return N.part(this.#tag, 'hourCycle'); }
    get language() { return N.part(this.#tag, 'language'); }
    get numberingSystem() { return N.part(this.#tag, 'numberingSystem'); }
    get numeric() { return N.part(this.#tag, 'numeric') === 'true'; }
    get region() { return N.part(this.#tag, 'region'); }
    get script() { return N.part(this.#tag, 'script'); }
    get variants() { return N.part(this.#tag, 'variants'); }
    maximize() { return new Locale(N.maximize(this.#tag)); }
    minimize() { return new Locale(N.minimize(this.#tag)); }
    toString() { return this.#tag; }
    getCalendars() { return listOf(N.info(this.#tag, 'calendars')); }
    getCollations() { return sorted(N.info(this.#tag, 'collations')); }
    getHourCycles() { return listOf(N.info(this.#tag, 'hourCycles')); }
    getNumberingSystems() { return listOf(N.info(this.#tag, 'numberingSystems')); }
    getTimeZones() {
      var zones = N.info(this.#tag, 'timeZones');
      return zones === undefined ? undefined : sorted(zones);
    }
    getTextInfo() { return { direction: N.info(this.#tag, 'direction') || undefined }; }
    getWeekInfo() {
      var week = N.info(this.#tag, 'week').split(';');
      return { firstDay: Number(week[0]), weekend: numbers(week[2].split('').join(',')) };
    }
  }
  define(Locale.prototype, Symbol.toStringTag, { value: 'Intl.Locale', configurable: true });

  // ---- segments and names --------------------------------------------------
  var segSlots = new WeakMap();
  function languageKnown(tag) { var l = language(tag); return l !== 'zxx' && l !== 'und' && N.dname('en', 'language', l, 'long', '') !== undefined; }
  function resolveKnown(requested, otherwise) {
    for (var i = 0; i < requested.length; i++) if (languageKnown(splitExtension(requested[i]).base)) return splitExtension(requested[i]).base;
    return otherwise === undefined ? defaultLocale : otherwise;
  }
  function Segmenter() {
    if (new.target === undefined) throw new TypeError("Constructor Intl.Segmenter requires 'new'");
    var self = instance(this, Segmenter);
    var requested = localeList(arguments[0]);
    var o = optionsObject(arguments[1]);
    matcherOption(o);
    var r = Object.create(null);
    r.locale = resolveKnown(requested);
    r.granularity = getOption(o, 'granularity', ['grapheme', 'word', 'sentence'], 'grapheme');
    apply(wmSet, segSlots, [self, r]);
    return self;
  }
  define(Segmenter, 'prototype', { writable: false });
  var iteratorPrototype = Object.getPrototypeOf(Object.getPrototypeOf([][Symbol.iterator]()));
  var segmentsSlots = new WeakMap(), segmentIterSlots = new WeakMap();
  var segmentsPrototype = {}, segmentIteratorPrototype = Object.create(iteratorPrototype);
  function segmentData(state, i) {
    var cuts = state.cuts, out = {};
    put(out, 'segment', state.input.slice(cuts[i][0], cuts[i][1]));
    put(out, 'index', cuts[i][0]);
    put(out, 'input', state.input);
    if (state.granularity === 'word') put(out, 'isWordLike', cuts[i][2]);
    return out;
  }
  function parseCuts(granularity, input) {
    var list = N.seg(granularity, input), cuts = [];
    if (list === undefined || list === '') return cuts;
    var parts = list.split(',');
    for (var i = 0; i < parts.length; i++) {
      var f = parts[i].split(':');
      append(cuts, [+f[0], +f[1], f[2] === '1']);
    }
    return cuts;
  }
  defineMethods(Segmenter.prototype, {
    segment(string) {
      var r = slotOf(segSlots, this, 'Segmenter');
      var input = `${string}`;
      var out = Object.create(segmentsPrototype);
      apply(wmSet, segmentsSlots, [out, { input: input, granularity: r.granularity, cuts: parseCuts(r.granularity, input) }]);
      return out;
    },
    resolvedOptions() { return copy(slotOf(segSlots, this, 'Segmenter')); },
  });
  defineMethods(segmentsPrototype, {
    containing(index) {
      var state = slotOf(segmentsSlots, this, 'Segments');
      var n = Math.trunc(+index);
      if (n !== n) n = 0;
      if (n < 0 || n >= state.input.length) return undefined;
      for (var i = 0; i < state.cuts.length; i++) if (n >= state.cuts[i][0] && n < state.cuts[i][1]) return segmentData(state, i);
      return undefined;
    },
  });
  hidden(segmentsPrototype, Symbol.iterator, { [Symbol.iterator]() {
    var state = slotOf(segmentsSlots, this, 'Segments');
    var it = Object.create(segmentIteratorPrototype);
    apply(wmSet, segmentIterSlots, [it, { state: state, at: 0 }]);
    return it;
  } }[Symbol.iterator]);
  defineMethods(segmentIteratorPrototype, {
    next() {
      var it = slotOf(segmentIterSlots, this, 'Segment Iterator');
      var result = {};
      if (it.at >= it.state.cuts.length) { put(result, 'value', undefined); put(result, 'done', true); return result; }
      put(result, 'value', segmentData(it.state, it.at++));
      put(result, 'done', false);
      return result;
    },
  });
  define(segmentIteratorPrototype, Symbol.toStringTag, { value: 'Segmenter String Iterator', configurable: true });
  hidden(Segmenter, 'supportedLocalesOf', supportedKnown);

  var nameSlots = new WeakMap();
  function DisplayNames() {
    if (new.target === undefined) throw new TypeError("Constructor Intl.DisplayNames requires 'new'");
    var self = instance(this, DisplayNames);
    var requested = localeList(arguments[0]);
    var o = optionsObject(arguments[1]);
    matcherOption(o);
    var r = Object.create(null);
    r.locale = resolveKnown(requested);
    r.style = getOption(o, 'style', ['narrow', 'short', 'long'], 'long');
    var type = getOption(o, 'type', ['language', 'region', 'script', 'currency', 'calendar', 'dateTimeField'], undefined);
    if (type === undefined) throw new TypeError('Required option type is missing');
    r.type = type;
    r.fallback = getOption(o, 'fallback', ['code', 'none'], 'code');
    var display = getOption(o, 'languageDisplay', ['dialect', 'standard'], 'dialect');
    if (type === 'language') r.languageDisplay = display;
    apply(wmSet, nameSlots, [self, r]);
    return self;
  }
  define(DisplayNames, 'prototype', { writable: false });
  define(DisplayNames, 'length', { value: 2, configurable: true });
  var languageRule = /^(?:[a-z]{2,3}|[a-z]{5,8})(?:-[a-z]{4})?(?:-(?:[a-z]{2}|[0-9]{3}))?(?:-(?:[a-z0-9]{5,8}|[0-9][a-z0-9]{3}))*$/i;
  var fieldNames = ['era', 'year', 'quarter', 'month', 'weekOfYear', 'weekday', 'day', 'dayPeriod', 'hour', 'minute', 'second', 'timeZoneName'];
  function codeFor(type, code) {
    if (type === 'language') {
      if (!languageRule.test(code)) throw new RangeError('Invalid language code : ' + code);
      return canonical(code);
    }
    if (type === 'region') {
      if (!/^(?:[a-z]{2}|[0-9]{3})$/i.test(code)) throw new RangeError('Invalid region code : ' + code);
      return code.toUpperCase();
    }
    if (type === 'script') {
      if (!/^[a-z]{4}$/i.test(code)) throw new RangeError('Invalid script code : ' + code);
      return code.charAt(0).toUpperCase() + code.slice(1).toLowerCase();
    }
    if (type === 'currency') {
      if (!/^[a-z]{3}$/i.test(code)) throw new RangeError('Invalid currency code : ' + code);
      return code.toUpperCase();
    }
    if (type === 'calendar') {
      if (!typeRule.test(code)) throw new RangeError('Invalid calendar code : ' + code);
      return code.toLowerCase();
    }
    if (!has(fieldNames, code)) throw new RangeError('Invalid dateTimeField code : ' + code);
    return code;
  }
  defineMethods(DisplayNames.prototype, {
    of(code) {
      var r = slotOf(nameSlots, this, 'DisplayNames');
      code = codeFor(r.type, `${code}`);
      var found = N.dname(r.locale, r.type, code, r.style, r.languageDisplay === undefined ? '' : r.languageDisplay);
      if (found !== undefined) return found;
      return r.fallback === 'code' ? code : undefined;
    },
    resolvedOptions() { return copy(slotOf(nameSlots, this, 'DisplayNames')); },
  });
  hidden(DisplayNames, 'supportedLocalesOf', supportedKnown);

  // ---- the Intl object -----------------------------------------------------
  var Intl = {};
  var constructors = { Collator: Collator, DateTimeFormat: DateTimeFormat, DisplayNames: DisplayNames, DurationFormat: DurationFormat, ListFormat: ListFormat, Locale: Locale, NumberFormat: NumberFormat, PluralRules: PluralRules, RelativeTimeFormat: RelativeTimeFormat, Segmenter: Segmenter };
  for (var name in constructors) {
    hidden(Intl, name, constructors[name]);
    define(constructors[name].prototype, Symbol.toStringTag, { value: 'Intl.' + name, configurable: true });
  }
  hidden(Intl, 'getCanonicalLocales', { getCanonicalLocales(locales) { return localeList(locales); } }.getCanonicalLocales);
  hidden(Intl, 'supportedValuesOf', {
    supportedValuesOf(key) {
      key = `${key}`;
      var list = N.values(key);
      if (list === undefined) throw new RangeError('Invalid key : ' + key);
      var out = list.split(',');
      if (key === 'timeZone') {
        for (var h = 1; h <= 14; h++) {
          if (h <= 12) append(out, 'Etc/GMT+' + h);
          append(out, 'Etc/GMT-' + h);
        }
        append(out, 'UTC');
        out.sort();
      }
      return out;
    },
  }.supportedValuesOf);
  define(Intl, Symbol.toStringTag, { value: 'Intl', configurable: true });

  // ---- toLocaleString and the like -----------------------------------------
  // A formatter without options is made once per locale.
  var kept = Object.create(null);
  function formatter(make, kind, locales, opts) {
    if (opts !== undefined || (locales !== undefined && typeof locales !== 'string')) return make(locales, opts);
    var key = kind + (locales === undefined ? '' : locales);
    return kept[key] || (kept[key] = make(locales, opts));
  }
  function dateMethod(name, needs, fills) {
    function make(locales, opts) {
      var o = Object.create(opts === undefined ? null : options(opts));
      var given = needs.some(function (field) { return o[field] !== undefined; });
      if (o.dateStyle === undefined && o.timeStyle === undefined && !given) fills.forEach(function (field) { o[field] = 'numeric'; });
      return apply(wmGet, dtfSlots, [new DateTimeFormat(locales, o)]);
    }
    hidden(Date.prototype, name, { [name](locales, opts) {
      var t = Date.prototype.getTime.call(this);
      return isFinite(t) ? formatMs(formatter(make, name, locales, opts), clip(t)) : 'Invalid Date';
    } }[name]);
    define(Date.prototype[name], 'length', { value: 0, configurable: true });
  }
  var day = ['year', 'month', 'day'], clock = ['hour', 'minute', 'second'];
  dateMethod('toLocaleString', ['weekday'].concat(day, 'dayPeriod', clock, 'fractionalSecondDigits'), day.concat(clock));
  dateMethod('toLocaleDateString', ['weekday'].concat(day), day);
  dateMethod('toLocaleTimeString', ['dayPeriod'].concat(clock, 'fractionalSecondDigits'), clock);
  function makeNumber(locales, opts) { return new NumberFormat(locales, opts); }
  var numberValue = Number.prototype.valueOf;
  hidden(Number.prototype, 'toLocaleString', { toLocaleString(locales, opts) {
    return formatter(makeNumber, 'number', locales, opts).format(numberValue.call(this));
  } }.toLocaleString);
  define(Number.prototype.toLocaleString, 'length', { value: 0, configurable: true });
  var bigintValue = BigInt.prototype.valueOf;
  hidden(BigInt.prototype, 'toLocaleString', { toLocaleString(locales, opts) {
    return formatter(makeNumber, 'number', locales, opts).format(bigintValue.call(this));
  } }.toLocaleString);
  define(BigInt.prototype.toLocaleString, 'length', { value: 0, configurable: true });
  function caseMethod(name, upper, builtin) {
    hidden(String.prototype, name, { [name](locales) {
      if (this === undefined || this === null) throw new TypeError('String.prototype.' + name + ' called on null or undefined');
      var text = `${this}`;
      var list = localeList(locales);
      var special = list.length === 0 ? undefined : N.lcase(language(list[0]), text, upper ? 'upper' : 'lower');
      return special !== undefined ? special : builtin.call(text);
    } }[name]);
  }
  caseMethod('toLocaleLowerCase', false, String.prototype.toLowerCase);
  define(String.prototype.toLocaleLowerCase, 'length', { value: 0, configurable: true });
  caseMethod('toLocaleUpperCase', true, String.prototype.toUpperCase);
  define(String.prototype.toLocaleUpperCase, 'length', { value: 0, configurable: true });
  hidden(globalThis, 'Intl', Intl);
})();
