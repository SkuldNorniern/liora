// ECMA-402 internationalization, self-hosted. Formats follow English (and
// Korean where they differ) conventions.
(function () {
  'use strict';
  var define = Object.defineProperty;
  function hidden(target, name, value) {
    define(target, name, { value: value, writable: true, enumerable: false, configurable: true });
  }

  var zone = globalThis.liora_zone;
  delete globalThis.liora_zone;

  // ---- locales -------------------------------------------------------------
  function canonical(tag) {
    if (typeof tag !== 'string' && !(tag instanceof Locale)) throw new TypeError('Language tag must be a string');
    tag = String(tag);
    if (!/^[A-Za-z]{2,8}(-[A-Za-z0-9]{1,8})*$/.test(tag.replace(/_/g, '-'))) throw new RangeError('Incorrect locale information provided');
    var parts = tag.replace(/_/g, '-').split('-');
    var out = [parts[0].toLowerCase()];
    for (var i = 1; i < parts.length; i++) {
      var p = parts[i];
      if (p.length === 4 && /^[A-Za-z]+$/.test(p) && i === 1) out.push(p.charAt(0).toUpperCase() + p.slice(1).toLowerCase());
      else if ((p.length === 2 && /^[A-Za-z]+$/.test(p)) || (p.length === 3 && /^\d+$/.test(p))) out.push(p.toUpperCase());
      else out.push(p.toLowerCase());
    }
    return out.join('-');
  }
  function localeList(locales) {
    if (locales === undefined) return [];
    if (typeof locales === 'string' || locales instanceof Locale) return [canonical(locales)];
    var list = [];
    var object = Object(locales);
    var length = object.length >>> 0;
    for (var i = 0; i < length; i++) {
      if (!(i in object)) continue;
      var c = canonical(object[i]);
      if (list.indexOf(c) < 0) list.push(c);
    }
    return list;
  }
  var defaultLocale = (function () {
    var nav = typeof navigator !== 'undefined' && navigator && navigator.language;
    try { return nav ? canonical(nav) : 'en-US'; } catch (e) { return 'en-US'; }
  })();
  function resolveLocale(locales) {
    var list = localeList(locales);
    return list.length ? list[0] : defaultLocale;
  }
  function language(locale) { return locale.split('-')[0]; }
  function options(value) {
    if (value === undefined) return Object.create(null);
    if (value === null) throw new TypeError('Options must be an object');
    return Object(value);
  }
  function getOption(opts, name, allowed, fallback) {
    var value = opts[name];
    if (value === undefined) return fallback;
    value = typeof allowed === 'boolean' ? Boolean(value) : String(value);
    if (Array.isArray(allowed) && allowed.indexOf(value) < 0) throw new RangeError('Value ' + value + ' out of range for ' + name);
    return value;
  }
  function getNumber(opts, name, min, max, fallback) {
    var value = opts[name];
    if (value === undefined) return fallback;
    value = Number(value);
    if (isNaN(value) || value < min || value > max) throw new RangeError(name + ' value is out of range.');
    return Math.floor(value);
  }
  function supportedLocalesOf(locales) { return localeList(locales); }

  // ---- numbers -------------------------------------------------------------
  var currencySymbols = { USD: '$', EUR: '€', GBP: '£', JPY: '¥', KRW: '₩', CNY: 'CN¥', INR: '₹', CAD: 'CA$', AUD: 'A$', BRL: 'R$', MXN: 'MX$', CHF: 'CHF', RUB: 'RUB' };
  var currencyDigits = { JPY: 0, KRW: 0 };
  function group(digits, separator) {
    var out = '';
    for (var i = 0; i < digits.length; i++) {
      if (i > 0 && (digits.length - i) % 3 === 0) out += separator;
      out += digits.charAt(i);
    }
    return out;
  }
  function fixed(value, minFraction, maxFraction) {
    var text = value.toFixed(maxFraction);
    if (maxFraction > minFraction && text.indexOf('.') >= 0) {
      var cut = text.length;
      while (cut > 0 && text.charAt(cut - 1) === '0' && text.length - cut < maxFraction - minFraction) cut--;
      text = text.slice(0, cut);
      if (text.charAt(text.length - 1) === '.') text = text.slice(0, -1);
    }
    return text;
  }
  function NumberFormat(locales, opts) {
    if (!(this instanceof NumberFormat)) return new NumberFormat(locales, opts);
    var o = options(opts);
    var r = this._r = { locale: resolveLocale(locales), numberingSystem: 'latn' };
    r.style = getOption(o, 'style', ['decimal', 'percent', 'currency', 'unit'], 'decimal');
    if (r.style === 'currency') {
      if (o.currency === undefined) throw new TypeError('Currency code is required with currency style.');
      r.currency = String(o.currency).toUpperCase();
      r.currencyDisplay = getOption(o, 'currencyDisplay', ['symbol', 'narrowSymbol', 'code', 'name'], 'symbol');
      r.currencySign = getOption(o, 'currencySign', ['standard', 'accounting'], 'standard');
    }
    if (r.style === 'unit') {
      if (o.unit === undefined) throw new TypeError('Unit is required with unit style.');
      r.unit = String(o.unit);
      r.unitDisplay = getOption(o, 'unitDisplay', ['short', 'narrow', 'long'], 'short');
    }
    var cd = r.style === 'currency' ? (r.currency in currencyDigits ? currencyDigits[r.currency] : 2) : 0;
    r.minimumIntegerDigits = getNumber(o, 'minimumIntegerDigits', 1, 21, 1);
    var defaultMax = r.style === 'currency' ? cd : r.style === 'percent' ? 0 : 3;
    r.minimumFractionDigits = getNumber(o, 'minimumFractionDigits', 0, 100, Math.min(cd, o.maximumFractionDigits !== undefined ? Number(o.maximumFractionDigits) : cd));
    r.maximumFractionDigits = getNumber(o, 'maximumFractionDigits', r.minimumFractionDigits, 100, Math.max(r.minimumFractionDigits, defaultMax));
    if (o.minimumSignificantDigits !== undefined || o.maximumSignificantDigits !== undefined) {
      r.minimumSignificantDigits = getNumber(o, 'minimumSignificantDigits', 1, 21, 1);
      r.maximumSignificantDigits = getNumber(o, 'maximumSignificantDigits', r.minimumSignificantDigits, 21, 21);
    }
    var grouping = o.useGrouping;
    r.useGrouping = grouping === undefined ? 'auto' : grouping === false ? false : grouping === true ? 'always' : String(grouping);
    r.notation = getOption(o, 'notation', ['standard', 'scientific', 'engineering', 'compact'], 'standard');
    if (r.notation === 'compact') r.compactDisplay = getOption(o, 'compactDisplay', ['short', 'long'], 'short');
    r.signDisplay = getOption(o, 'signDisplay', ['auto', 'never', 'always', 'exceptZero', 'negative'], 'auto');
  }
  function finiteNumber(big) {
    var n = Number(big);
    return isFinite(n) ? n : (n > 0 ? Number.MAX_VALUE : -Number.MAX_VALUE);
  }
  function formatNumberParts(r, x) {
    x = Number(x);
    var parts = [];
    var negative = x < 0 || (x === 0 && 1 / x < 0);
    var magnitude = Math.abs(x);
    if (r.style === 'percent') magnitude *= 100;
    var suffix = '';
    if (r.notation === 'compact' && isFinite(magnitude)) {
      var units = r.compactDisplay === 'long' ? [[1e12, ' trillion'], [1e9, ' billion'], [1e6, ' million'], [1e3, ' thousand']] : [[1e12, 'T'], [1e9, 'B'], [1e6, 'M'], [1e3, 'K']];
      if (language(r.locale) === 'ko') units = [[1e12, '조'], [1e8, '억'], [1e4, '만'], [1e3, '천']];
      for (var u = 0; u < units.length; u++) {
        if (magnitude >= units[u][0]) { magnitude /= units[u][0]; suffix = units[u][1]; break; }
      }
      if (r.minimumSignificantDigits === undefined && magnitude < 100) magnitude = Math.round(magnitude * 10) / 10;
      else magnitude = Math.round(magnitude);
    }
    var text;
    if (!isFinite(magnitude)) text = isNaN(magnitude) ? 'NaN' : '∞';
    else if (r.notation === 'scientific' || r.notation === 'engineering') {
      var exp = magnitude === 0 ? 0 : Math.floor(Math.log(magnitude) / Math.LN10);
      if (r.notation === 'engineering') exp -= ((exp % 3) + 3) % 3;
      text = fixed(magnitude / Math.pow(10, exp), 0, 3) + 'E' + exp;
    } else if (r.maximumSignificantDigits !== undefined) {
      text = String(Number(magnitude.toPrecision(r.maximumSignificantDigits)));
    } else if (suffix) {
      text = String(magnitude);
    } else {
      text = fixed(magnitude, r.minimumFractionDigits, r.maximumFractionDigits);
    }
    var integer = text, fraction = '';
    var dot = text.indexOf('.');
    if (dot >= 0 && isFinite(magnitude)) { integer = text.slice(0, dot); fraction = text.slice(dot + 1); }
    while (integer.length < r.minimumIntegerDigits && /^\d+$/.test(integer)) integer = '0' + integer;
    var useGroup = r.useGrouping === 'always' || (r.useGrouping === 'auto' || r.useGrouping === 'min2' ? (r.useGrouping !== 'min2' || integer.length >= 5) : false);
    var isZero = magnitude === 0 || Number(text) === 0;
    var sign = '';
    switch (r.signDisplay) {
      case 'auto': sign = negative ? '-' : ''; break;
      case 'always': sign = negative ? '-' : '+'; break;
      case 'exceptZero': sign = isZero ? '' : negative ? '-' : '+'; break;
      case 'negative': sign = negative && !isZero ? '-' : ''; break;
      default: sign = '';
    }
    var accounting = r.currencySign === 'accounting' && sign === '-';
    if (accounting) parts.push({ type: 'literal', value: '(' });
    else if (sign) parts.push({ type: sign === '-' ? 'minusSign' : 'plusSign', value: sign });
    if (r.style === 'currency') {
      var symbol = r.currencyDisplay === 'code' ? r.currency + ' ' : r.currencyDisplay === 'name' ? '' : (currencySymbols[r.currency] || r.currency + ' ');
      if (symbol) parts.push({ type: 'currency', value: symbol });
    }
    if (!isFinite(magnitude)) parts.push({ type: isNaN(magnitude) ? 'nan' : 'infinity', value: integer });
    else if (/E/.test(integer + fraction)) {
      var e = (integer + (fraction ? '.' + fraction : '')).split('E');
      parts.push({ type: 'integer', value: e[0] });
      parts.push({ type: 'exponentSeparator', value: 'E' });
      parts.push({ type: 'exponentInteger', value: e[1] });
    } else {
      if (useGroup) {
        var grouped = group(integer, ',').split(',');
        for (var g = 0; g < grouped.length; g++) {
          if (g > 0) parts.push({ type: 'group', value: ',' });
          parts.push({ type: 'integer', value: grouped[g] });
        }
      } else parts.push({ type: 'integer', value: integer });
      if (fraction) {
        parts.push({ type: 'decimal', value: '.' });
        parts.push({ type: 'fraction', value: fraction });
      }
    }
    if (suffix) {
      if (suffix.charAt(0) === ' ') parts.push({ type: 'literal', value: ' ' });
      parts.push({ type: 'compact', value: suffix.trim() });
    }
    if (r.style === 'percent') parts.push({ type: 'percentSign', value: '%' });
    if (r.style === 'currency' && r.currencyDisplay === 'name') parts.push({ type: 'literal', value: ' ' }, { type: 'currency', value: r.currency });
    if (r.style === 'unit') parts.push({ type: 'literal', value: ' ' }, { type: 'unit', value: r.unit });
    if (accounting) parts.push({ type: 'literal', value: ')' });
    return parts;
  }
  function join(parts) {
    var out = '';
    for (var i = 0; i < parts.length; i++) out += parts[i].value;
    return out;
  }
  hidden(NumberFormat.prototype, 'formatToParts', function (x) { return formatNumberParts(this._r, x); });
  define(NumberFormat.prototype, 'format', {
    get: function () {
      var r = this._r;
      return function (x) { return join(formatNumberParts(r, typeof x === 'bigint' ? finiteNumber(x) : x)); };
    },
    configurable: true,
  });
  hidden(NumberFormat.prototype, 'formatRange', function (a, b) { return this.format(a) + '–' + this.format(b); });
  hidden(NumberFormat.prototype, 'resolvedOptions', function () { return Object.assign({}, this._r); });
  hidden(NumberFormat, 'supportedLocalesOf', supportedLocalesOf);

  // ---- dates ---------------------------------------------------------------
  var monthsLong = ['January', 'February', 'March', 'April', 'May', 'June', 'July', 'August', 'September', 'October', 'November', 'December'];
  var weekdaysLong = ['Sunday', 'Monday', 'Tuesday', 'Wednesday', 'Thursday', 'Friday', 'Saturday'];
  var koWeekdays = ['일요일', '월요일', '화요일', '수요일', '목요일', '금요일', '토요일'];
  var dateFields = ['weekday', 'era', 'year', 'month', 'day'];
  var timeFields = ['dayPeriod', 'hour', 'minute', 'second', 'fractionalSecondDigits'];
  function DateTimeFormat(locales, opts) {
    if (!(this instanceof DateTimeFormat)) return new DateTimeFormat(locales, opts);
    var o = options(opts);
    var r = this._r = { locale: resolveLocale(locales), calendar: 'gregory', numberingSystem: 'latn' };
    var zoneName = o.timeZone === undefined ? zone.name() : String(o.timeZone);
    if (/^(utc|etc\/utc|etc\/gmt|gmt)$/i.test(zoneName)) zoneName = 'UTC';
    if (zoneName !== zone.name() && zone.offset(zoneName, 0) === undefined && !/^[A-Za-z_]+(\/[A-Za-z_+\-0-9]+)+$/.test(zoneName)) throw new RangeError('Invalid time zone specified: ' + zoneName);
    r.timeZone = zoneName;
    r.dateStyle = getOption(o, 'dateStyle', ['full', 'long', 'medium', 'short'], undefined);
    r.timeStyle = getOption(o, 'timeStyle', ['full', 'long', 'medium', 'short'], undefined);
    var any = false;
    var names = { weekday: ['narrow', 'short', 'long'], era: ['narrow', 'short', 'long'], year: ['2-digit', 'numeric'], month: ['2-digit', 'numeric', 'narrow', 'short', 'long'], day: ['2-digit', 'numeric'], hour: ['2-digit', 'numeric'], minute: ['2-digit', 'numeric'], second: ['2-digit', 'numeric'], timeZoneName: ['short', 'long', 'shortOffset', 'longOffset', 'shortGeneric', 'longGeneric'] };
    for (var key in names) {
      var value = getOption(o, key, names[key], undefined);
      if (value !== undefined) { r[key] = value; if (key !== 'timeZoneName') any = true; }
    }
    if (o.fractionalSecondDigits !== undefined) { r.fractionalSecondDigits = getNumber(o, 'fractionalSecondDigits', 1, 3, undefined); any = true; }
    if (r.dateStyle || r.timeStyle) {
      if (any) throw new TypeError("Can't set option with dateStyle or timeStyle");
    } else if (!any) {
      r.year = 'numeric'; r.month = 'numeric'; r.day = 'numeric';
    }
    var h12 = o.hour12 !== undefined ? Boolean(o.hour12) : o.hourCycle !== undefined ? /h1[12]/.test(o.hourCycle) : /^(en|ko|hi|ar|bn|ur|ta|te|vi-VN-u-hc-h12)$/.test(language(r.locale));
    if (r.hour !== undefined || r.timeStyle) { r.hourCycle = h12 ? 'h12' : 'h23'; r.hour12 = h12; }
  }
  function pad(n, width) { var s = String(n); while (s.length < width) s = '0' + s; return s; }
  function gmtName(offset, full) {
    var minutes = Math.abs(offset) / 60000;
    if (!minutes) return 'GMT';
    var hours = Math.floor(minutes / 60);
    return 'GMT' + (offset < 0 ? '-' : '+') + (full ? pad(hours, 2) : hours) + (full || minutes % 60 ? ':' + pad(minutes % 60, 2) : '');
  }
  function dateParts(r, date) {
    var t = date === undefined ? Date.now() : Number(date instanceof Date ? date.getTime() : date);
    if (!isFinite(t)) throw new RangeError('Invalid time value');
    var offset = zone.offset(r.timeZone, t) || 0;
    var d = new Date(t + offset);
    var ko = language(r.locale) === 'ko';
    var f = { weekday: r.weekday, year: r.year, month: r.month, day: r.day, hour: r.hour, minute: r.minute, second: r.second };
    var styleDate = { full: { weekday: 'long', year: 'numeric', month: 'long', day: 'numeric' }, long: { year: 'numeric', month: 'long', day: 'numeric' }, medium: { year: 'numeric', month: 'short', day: 'numeric' }, short: { year: '2-digit', month: 'numeric', day: 'numeric' } };
    var styleTime = { full: { hour: 'numeric', minute: '2-digit', second: '2-digit' }, long: { hour: 'numeric', minute: '2-digit', second: '2-digit' }, medium: { hour: 'numeric', minute: '2-digit', second: '2-digit' }, short: { hour: 'numeric', minute: '2-digit' } };
    if (r.dateStyle) Object.assign(f, styleDate[r.dateStyle]);
    if (r.timeStyle) Object.assign(f, styleTime[r.timeStyle]);
    var y = d.getUTCFullYear(), mo = d.getUTCMonth(), da = d.getUTCDate(), wd = d.getUTCDay();
    var h = d.getUTCHours(), mi = d.getUTCMinutes(), s = d.getUTCSeconds();
    var parts = [];
    function lit(v) { if (parts.length) parts.push({ type: 'literal', value: v }); }
    function num(v, style) { return style === '2-digit' ? pad(v % 100, 2) : String(v); }
    var textMonth = f.month === 'long' || f.month === 'short' || f.month === 'narrow';
    if (ko) {
      if (f.year) parts.push({ type: 'year', value: num(y, f.year) + (textMonth ? '년' : '') });
      if (f.month) { lit(textMonth ? ' ' : '. '); parts.push({ type: 'month', value: String(mo + 1) + (textMonth ? '월' : '') }); }
      if (f.day) { lit(textMonth ? ' ' : '. '); parts.push({ type: 'day', value: num(da, f.day) + (textMonth ? '일' : '') }); if (!textMonth) parts.push({ type: 'literal', value: '.' }); }
      if (f.weekday) { lit(' '); parts.push({ type: 'weekday', value: f.weekday === 'long' ? koWeekdays[wd] : koWeekdays[wd].charAt(0) }); }
    } else {
      var monthText = f.month === 'long' ? monthsLong[mo] : f.month === 'short' ? monthsLong[mo].slice(0, 3) : f.month === 'narrow' ? monthsLong[mo].charAt(0) : num(mo + 1, f.month);
      if (f.weekday) parts.push({ type: 'weekday', value: f.weekday === 'long' ? weekdaysLong[wd] : f.weekday === 'short' ? weekdaysLong[wd].slice(0, 3) : weekdaysLong[wd].charAt(0) });
      if (textMonth) {
        if (f.month) { lit(', '); parts.push({ type: 'month', value: monthText }); }
        if (f.day) { lit(' '); parts.push({ type: 'day', value: num(da, f.day) }); }
        if (f.year) { lit(f.day ? ', ' : ' '); parts.push({ type: 'year', value: num(y, f.year) }); }
      } else {
        var first = true;
        if (f.weekday && (f.month || f.day || f.year)) { parts.push({ type: 'literal', value: ', ' }); first = false; }
        var seq = [];
        if (f.month) seq.push({ type: 'month', value: monthText });
        if (f.day) seq.push({ type: 'day', value: num(da, f.day) });
        if (f.year) seq.push({ type: 'year', value: num(y, f.year) });
        for (var i = 0; i < seq.length; i++) {
          if (i > 0) parts.push({ type: 'literal', value: '/' });
          parts.push(seq[i]);
        }
        void first;
      }
    }
    if (f.hour || f.minute || f.second) {
      var h12 = r.hour12 !== false;
      if (parts.length) parts.push({ type: 'literal', value: ko ? ' ' : ', ' });
      var period = h < 12 ? (ko ? '오전' : 'AM') : (ko ? '오후' : 'PM');
      var hour = h12 ? (h % 12 || 12) : h;
      if (ko && h12 && f.hour) { parts.push({ type: 'dayPeriod', value: period }); parts.push({ type: 'literal', value: ' ' }); }
      if (f.hour) parts.push({ type: 'hour', value: f.hour === '2-digit' || (!h12 && (f.minute)) ? pad(hour, 2) : String(hour) });
      if (f.minute) { if (f.hour) parts.push({ type: 'literal', value: ':' }); parts.push({ type: 'minute', value: f.hour ? pad(mi, 2) : num(mi, f.minute) }); }
      if (f.second) { if (f.minute || f.hour) parts.push({ type: 'literal', value: ':' }); parts.push({ type: 'second', value: f.minute ? pad(s, 2) : num(s, f.second) }); }
      if (r.fractionalSecondDigits) { parts.push({ type: 'literal', value: '.' }); parts.push({ type: 'fractionalSecond', value: pad(d.getUTCMilliseconds(), 3).slice(0, r.fractionalSecondDigits) }); }
      if (!ko && h12 && f.hour) { parts.push({ type: 'literal', value: ' ' }); parts.push({ type: 'dayPeriod', value: period }); }
    }
    if (r.timeZoneName || r.timeStyle === 'full' || r.timeStyle === 'long') {
      parts.push({ type: 'literal', value: ' ' });
      parts.push({ type: 'timeZoneName', value: r.timeZone === 'UTC' ? (r.timeZoneName === 'long' ? 'Coordinated Universal Time' : 'UTC') : gmtName(offset, /^long/.test(r.timeZoneName)) });
    }
    return parts;
  }
  hidden(DateTimeFormat.prototype, 'formatToParts', function (date) { return dateParts(this._r, date); });
  define(DateTimeFormat.prototype, 'format', {
    get: function () { var r = this._r; return function (date) { return join(dateParts(r, date)); }; },
    configurable: true,
  });
  function rangeParts(first, second, separator) {
    function from(source) { return function (part) { return { type: part.type, value: part.value, source: source }; }; }
    if (join(first) === join(second)) return first.map(from('shared'));
    return first.map(from('startRange')).concat({ type: 'literal', value: separator, source: 'shared' }, second.map(from('endRange')));
  }
  hidden(DateTimeFormat.prototype, 'formatRangeToParts', function (a, b) {
    if (a === undefined || b === undefined) throw new TypeError('Start and end dates are required');
    return rangeParts(dateParts(this._r, a), dateParts(this._r, b), ' – ');
  });
  hidden(DateTimeFormat.prototype, 'formatRange', function (a, b) { return join(this.formatRangeToParts(a, b)); });
  hidden(NumberFormat.prototype, 'formatRangeToParts', function (a, b) {
    return rangeParts(formatNumberParts(this._r, a), formatNumberParts(this._r, b), '–');
  });
  hidden(DateTimeFormat.prototype, 'resolvedOptions', function () { return Object.assign({}, this._r); });
  hidden(DateTimeFormat, 'supportedLocalesOf', supportedLocalesOf);

  // ---- collation, plurals, relative time, lists --------------------------
  function Collator(locales, opts) {
    if (!(this instanceof Collator)) return new Collator(locales, opts);
    var o = options(opts);
    this._r = {
      locale: resolveLocale(locales), usage: getOption(o, 'usage', ['sort', 'search'], 'sort'),
      sensitivity: getOption(o, 'sensitivity', ['base', 'accent', 'case', 'variant'], 'variant'),
      ignorePunctuation: getOption(o, 'ignorePunctuation', true, false), collation: 'default',
      numeric: getOption(o, 'numeric', true, false), caseFirst: getOption(o, 'caseFirst', ['upper', 'lower', 'false'], 'false'),
    };
  }
  function strip(text) { return typeof text.normalize === 'function' ? text.normalize('NFD').replace(/[̀-ͯ]/g, '') : text; }
  function compareStrings(r, a, b) {
    a = String(a); b = String(b);
    if (r.ignorePunctuation) { a = a.replace(/[^\w\s]/g, ''); b = b.replace(/[^\w\s]/g, ''); }
    var ka = a, kb = b;
    if (r.sensitivity === 'base' || r.sensitivity === 'accent') { ka = ka.toLowerCase(); kb = kb.toLowerCase(); }
    if (r.sensitivity === 'base' || r.sensitivity === 'case') { ka = strip(ka); kb = strip(kb); }
    var primaryA = strip(ka.toLowerCase()), primaryB = strip(kb.toLowerCase());
    var result = r.numeric ? naturalCompare(primaryA, primaryB) : (primaryA < primaryB ? -1 : primaryA > primaryB ? 1 : 0);
    if (result !== 0) return result;
    if (ka === kb) return 0;
    var lowerFirst = r.caseFirst !== 'upper';
    for (var i = 0; i < Math.min(ka.length, kb.length); i++) {
      var x = ka.charAt(i), y = kb.charAt(i);
      if (x !== y) {
        if (x.toLowerCase() === y.toLowerCase()) return (x === x.toLowerCase()) === lowerFirst ? -1 : 1;
        return x < y ? -1 : 1;
      }
    }
    return ka.length < kb.length ? -1 : 1;
  }
  function naturalCompare(a, b) {
    var re = /(\d+|\D+)/g;
    var pa = a.match(re) || [], pb = b.match(re) || [];
    for (var i = 0; i < Math.min(pa.length, pb.length); i++) {
      var x = pa[i], y = pb[i];
      if (/^\d/.test(x) && /^\d/.test(y)) { var d = Number(x) - Number(y); if (d) return d < 0 ? -1 : 1; }
      else if (x !== y) return x < y ? -1 : 1;
    }
    return pa.length === pb.length ? 0 : pa.length < pb.length ? -1 : 1;
  }
  define(Collator.prototype, 'compare', {
    get: function () { var r = this._r; return function (a, b) { return compareStrings(r, a, b); }; },
    configurable: true,
  });
  hidden(Collator.prototype, 'resolvedOptions', function () { return Object.assign({}, this._r); });
  hidden(Collator, 'supportedLocalesOf', supportedLocalesOf);

  function PluralRules(locales, opts) {
    if (!(this instanceof PluralRules)) throw new TypeError("Constructor Intl.PluralRules requires 'new'");
    var o = options(opts);
    this._r = { locale: resolveLocale(locales), type: getOption(o, 'type', ['cardinal', 'ordinal'], 'cardinal'), minimumIntegerDigits: 1, minimumFractionDigits: 0, maximumFractionDigits: 3 };
  }
  function plural(r, n) {
    n = Number(n);
    if (language(r.locale) === 'ko' || language(r.locale) === 'ja' || language(r.locale) === 'zh') return 'other';
    if (r.type === 'ordinal') {
      var ten = n % 10, hundred = n % 100;
      if (ten === 1 && hundred !== 11) return 'one';
      if (ten === 2 && hundred !== 12) return 'two';
      if (ten === 3 && hundred !== 13) return 'few';
      return 'other';
    }
    return n === 1 ? 'one' : 'other';
  }
  hidden(PluralRules.prototype, 'select', function (n) { return plural(this._r, n); });
  hidden(PluralRules.prototype, 'resolvedOptions', function () {
    var o = Object.assign({}, this._r);
    o.pluralCategories = o.type === 'ordinal' ? ['few', 'one', 'two', 'other'] : ['one', 'other'];
    return o;
  });
  hidden(PluralRules, 'supportedLocalesOf', supportedLocalesOf);

  var relativeUnits = ['year', 'quarter', 'month', 'week', 'day', 'hour', 'minute', 'second'];
  function RelativeTimeFormat(locales, opts) {
    if (!(this instanceof RelativeTimeFormat)) throw new TypeError("Constructor Intl.RelativeTimeFormat requires 'new'");
    var o = options(opts);
    this._r = { locale: resolveLocale(locales), style: getOption(o, 'style', ['long', 'short', 'narrow'], 'long'), numeric: getOption(o, 'numeric', ['always', 'auto'], 'always'), numberingSystem: 'latn' };
  }
  hidden(RelativeTimeFormat.prototype, 'format', function (value, unit) {
    value = Number(value);
    unit = String(unit).replace(/s$/, '');
    if (relativeUnits.indexOf(unit) < 0) throw new RangeError('Invalid unit argument for format() \'' + unit + '\'');
    var r = this._r;
    if (r.numeric === 'auto') {
      var special = { day: { '-1': 'yesterday', '0': 'today', '1': 'tomorrow' }, year: { '-1': 'last year', '0': 'this year', '1': 'next year' }, month: { '-1': 'last month', '0': 'this month', '1': 'next month' }, week: { '-1': 'last week', '0': 'this week', '1': 'next week' }, second: { '0': 'now' } };
      if (special[unit] && special[unit][String(value)] !== undefined && language(r.locale) !== 'ko') return special[unit][String(value)];
    }
    var abs = Math.abs(value);
    var formatted = new NumberFormat(r.locale).format(abs);
    if (language(r.locale) === 'ko') {
      var koUnits = { year: '년', quarter: '분기', month: '개월', week: '주', day: '일', hour: '시간', minute: '분', second: '초' };
      return formatted + koUnits[unit] + (value < 0 || (value === 0 && 1 / value < 0) ? ' 전' : ' 후');
    }
    var label = unit + (abs === 1 ? '' : 's');
    return value < 0 || (value === 0 && 1 / value < 0) ? formatted + ' ' + label + ' ago' : 'in ' + formatted + ' ' + label;
  });
  hidden(RelativeTimeFormat.prototype, 'formatToParts', function (value, unit) { return [{ type: 'literal', value: this.format(value, unit) }]; });
  hidden(RelativeTimeFormat.prototype, 'resolvedOptions', function () { return Object.assign({}, this._r); });
  hidden(RelativeTimeFormat, 'supportedLocalesOf', supportedLocalesOf);

  function ListFormat(locales, opts) {
    if (!(this instanceof ListFormat)) throw new TypeError("Constructor Intl.ListFormat requires 'new'");
    var o = options(opts);
    this._r = { locale: resolveLocale(locales), type: getOption(o, 'type', ['conjunction', 'disjunction', 'unit'], 'conjunction'), style: getOption(o, 'style', ['long', 'short', 'narrow'], 'long') };
  }
  hidden(ListFormat.prototype, 'format', function (list) {
    var items = [];
    for (var item of list) {
      if (typeof item !== 'string') throw new TypeError('Iterable yielded ' + item + ' which is not a string');
      items.push(item);
    }
    var r = this._r;
    var ko = language(r.locale) === 'ko';
    var word = r.type === 'disjunction' ? (ko ? ' 또는 ' : ' or ') : r.type === 'unit' ? ' ' : (ko ? ' 및 ' : r.style === 'long' ? ' and ' : ' & ');
    if (items.length < 2) return items.join('');
    if (items.length === 2) return items[0] + (r.type === 'unit' ? ', ' : word) + items[1];
    return items.slice(0, -1).join(', ') + (ko || r.type === 'unit' ? ', ' : ',' + word) + items[items.length - 1];
  });
  hidden(ListFormat.prototype, 'resolvedOptions', function () { return Object.assign({}, this._r); });
  hidden(ListFormat, 'supportedLocalesOf', supportedLocalesOf);

  // ---- locales, segments, names -------------------------------------------
  function Locale(tag, opts) {
    if (!(this instanceof Locale)) throw new TypeError("Constructor Intl.Locale requires 'new'");
    var text = tag instanceof Locale ? tag.toString() : tag;
    if (typeof text !== 'string') throw new TypeError('First argument to Intl.Locale constructor must be a string or Locale object');
    var c = canonical(text).split('-u-')[0].split('-');
    var o = options(opts);
    this._language = o.language !== undefined ? String(o.language) : c[0];
    for (var i = 1; i < c.length; i++) {
      if (c[i].length === 4 && !this._script) this._script = c[i];
      else if ((c[i].length === 2 || /^\d{3}$/.test(c[i])) && !this._region) this._region = c[i];
    }
    if (o.script !== undefined) this._script = String(o.script);
    if (o.region !== undefined) this._region = String(o.region);
    this._calendar = o.calendar; this._hourCycle = o.hourCycle; this._numberingSystem = o.numberingSystem;
  }
  var localeProto = Locale.prototype;
  hidden(localeProto, 'toString', function () { return this.baseName; });
  define(localeProto, 'baseName', { get: function () { return [this._language, this._script, this._region].filter(Boolean).join('-'); }, configurable: true });
  define(localeProto, 'language', { get: function () { return this._language; }, configurable: true });
  define(localeProto, 'script', { get: function () { return this._script; }, configurable: true });
  define(localeProto, 'region', { get: function () { return this._region; }, configurable: true });
  define(localeProto, 'calendar', { get: function () { return this._calendar; }, configurable: true });
  define(localeProto, 'hourCycle', { get: function () { return this._hourCycle; }, configurable: true });
  define(localeProto, 'numberingSystem', { get: function () { return this._numberingSystem; }, configurable: true });
  var likely = { en: ['Latn', 'US'], ko: ['Kore', 'KR'], ja: ['Jpan', 'JP'], zh: ['Hans', 'CN'], de: ['Latn', 'DE'], fr: ['Latn', 'FR'], es: ['Latn', 'ES'], pt: ['Latn', 'BR'], it: ['Latn', 'IT'], ru: ['Cyrl', 'RU'], ar: ['Arab', 'EG'], hi: ['Deva', 'IN'] };
  hidden(localeProto, 'maximize', function () {
    var add = likely[this._language] || [];
    return new Locale([this._language, this._script || add[0], this._region || add[1]].filter(Boolean).join('-'));
  });
  hidden(localeProto, 'minimize', function () { return new Locale(this._language); });

  function Segmenter(locales, opts) {
    if (!(this instanceof Segmenter)) throw new TypeError("Constructor Intl.Segmenter requires 'new'");
    var o = options(opts);
    this._r = { locale: resolveLocale(locales), granularity: getOption(o, 'granularity', ['grapheme', 'word', 'sentence'], 'grapheme') };
  }
  function segments(r, input) {
    var out = [];
    var re = r.granularity === 'word' ? /[\p{L}\p{N}_']+|\s+|[^\p{L}\p{N}_'\s]/gu : r.granularity === 'sentence' ? /[^.!?]+[.!?]*\s*/g : /\P{M}\p{M}*|[\s\S]/gu;
    var m;
    while ((m = re.exec(input)) !== null) {
      if (m[0] === '') { re.lastIndex++; continue; }
      var seg = { segment: m[0], index: m.index, input: input };
      if (r.granularity === 'word') seg.isWordLike = /[\p{L}\p{N}]/u.test(m[0]);
      out.push(seg);
    }
    return out;
  }
  hidden(Segmenter.prototype, 'segment', function (input) {
    input = String(input);
    var list = segments(this._r, input);
    var result = {
      containing: function (index) {
        index = Number(index) || 0;
        for (var i = 0; i < list.length; i++) if (index >= list[i].index && index < list[i].index + list[i].segment.length) return list[i];
        return undefined;
      },
    };
    result[Symbol.iterator] = function () { return list[Symbol.iterator](); };
    return result;
  });
  hidden(Segmenter.prototype, 'resolvedOptions', function () { return Object.assign({}, this._r); });
  hidden(Segmenter, 'supportedLocalesOf', supportedLocalesOf);

  var languageNames = { en: 'English', ko: 'Korean', ja: 'Japanese', zh: 'Chinese', de: 'German', fr: 'French', es: 'Spanish', pt: 'Portuguese', it: 'Italian', ru: 'Russian', ar: 'Arabic', hi: 'Hindi' };
  var regionNames = { US: 'United States', KR: 'South Korea', JP: 'Japan', CN: 'China', DE: 'Germany', FR: 'France', ES: 'Spain', BR: 'Brazil', IT: 'Italy', RU: 'Russia', IN: 'India', GB: 'United Kingdom', CA: 'Canada', AU: 'Australia', MX: 'Mexico', EG: 'Egypt' };
  function DisplayNames(locales, opts) {
    if (!(this instanceof DisplayNames)) throw new TypeError("Constructor Intl.DisplayNames requires 'new'");
    var o = options(opts);
    var type = getOption(o, 'type', ['language', 'region', 'script', 'currency', 'calendar', 'dateTimeField'], undefined);
    if (type === undefined) throw new TypeError('Required option type is missing');
    this._r = { locale: resolveLocale(locales), style: getOption(o, 'style', ['narrow', 'short', 'long'], 'long'), type: type, fallback: getOption(o, 'fallback', ['code', 'none'], 'code') };
  }
  hidden(DisplayNames.prototype, 'of', function (code) {
    code = String(code);
    var r = this._r;
    var table = r.type === 'language' ? languageNames : r.type === 'region' ? regionNames : {};
    var found = table[r.type === 'region' ? code.toUpperCase() : code.toLowerCase()];
    return found !== undefined ? found : r.fallback === 'code' ? code : undefined;
  });
  hidden(DisplayNames.prototype, 'resolvedOptions', function () { return Object.assign({}, this._r); });
  hidden(DisplayNames, 'supportedLocalesOf', supportedLocalesOf);

  // ---- the Intl object -----------------------------------------------------
  var Intl = {};
  var constructors = { Collator: Collator, DateTimeFormat: DateTimeFormat, DisplayNames: DisplayNames, ListFormat: ListFormat, Locale: Locale, NumberFormat: NumberFormat, PluralRules: PluralRules, RelativeTimeFormat: RelativeTimeFormat, Segmenter: Segmenter };
  for (var name in constructors) {
    hidden(Intl, name, constructors[name]);
    define(constructors[name].prototype, Symbol.toStringTag, { value: 'Intl.' + name, configurable: true });
  }
  hidden(Intl, 'getCanonicalLocales', function (locales) { return localeList(locales); });
  hidden(Intl, 'supportedValuesOf', function (key) {
    var values = { calendar: ['gregory'], collation: ['default'], currency: Object.keys(currencySymbols).sort(), numberingSystem: ['latn'], timeZone: ['UTC'], unit: ['byte', 'day', 'hour', 'kilobyte', 'kilometer', 'megabyte', 'meter', 'minute', 'month', 'percent', 'second', 'week', 'year'] }[String(key)];
    if (!values) throw new RangeError('Invalid key : ' + key);
    return values.slice();
  });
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
      return new DateTimeFormat(locales, o);
    }
    hidden(Date.prototype, name, { [name](locales, opts) {
      var t = Date.prototype.getTime.call(this);
      return isFinite(t) ? formatter(make, name, locales, opts).format(t) : 'Invalid Date';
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
  hidden(globalThis, 'Intl', Intl);
})();
