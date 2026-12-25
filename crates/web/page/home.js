// The page before a session: the computers one can connect to, and the settings.

import { el } from './menu.js';

const $ = (id) => document.getElementById(id);
const OS = ['Mac', 'Windows'];

export const store = {
  get(key, or) {
    try {
      return JSON.parse(localStorage.getItem(`uulan.${key}`)) ?? or;
    } catch {
      return or;
    }
  },
  set(key, v) {
    try {
      localStorage.setItem(`uulan.${key}`, JSON.stringify(v));
    } catch {
      // Private windows may not keep anything: it holds for this visit.
    }
  },
};

export class Home {
  /** `s`: {connect(device, password), settings, saveSettings(), touch, saveTouch(), coarse, pickPrivacy(), clearPrivacy()}. */
  constructor(s) {
    this.s = s;
    this.saved = store.get('devices', []);
    this.found = [];
    this.info = null;
    $('rescan').onclick = () => this.scan();
    $('manual').onsubmit = (e) => {
      e.preventDefault();
      const m = /^\[?([^\]\s]+?)\]?(?::(\d{1,5}))?$/.exec($('address').value.trim());
      if (m) this.open({ host: m[1], port: Number(m[2] ?? 47800), name: m[1] });
    };
    $('password-no').onclick = () => $('password').close('no');
  }

  async start() {
    this.info = await fetch('api/info', { cache: 'no-store' }).then((r) => r.json());
    $('via').textContent = `由 ${this.info.name} 提供`;
    $('manual').hidden = !this.info.others;
    this.draw();
    if (this.info.others) this.scan();
    else $('rescan').hidden = true;
  }

  async scan() {
    const b = $('rescan');
    b.disabled = true;
    b.textContent = '正在搜索…';
    const known = this.saved.filter((d) => !d.here && d.host).map((d) => `${d.host}:${d.port}`).join(',');
    try {
      this.found = await fetch(`api/devices?saved=${encodeURI(known)}`, { cache: 'no-store' }).then((r) => r.json());
      this.draw();
    } catch {
      // The gateway is away: what is known stays listed.
    }
    b.disabled = false;
    b.textContent = '重新搜索';
  }

  same(a, b) {
    return a.id && b.id ? a.id === b.id : !!a.here === !!b.here && a.host === b.host && a.port === b.port;
  }

  list() {
    const { info } = this;
    const here = { here: true, id: info.id, name: info.name, os: info.os, port: info.port, online: true };
    const all = [here];
    for (const f of this.found) if (!f.here && !all.some((d) => this.same(d, f))) all.push({ ...f, online: true });
    if (info.others) for (const d of this.saved) if (!all.some((x) => this.same(x, d)) && !d.here) all.push({ ...d, online: false });
    return all.map((d) => ({ ...this.saved.find((x) => this.same(x, d)), ...d }));
  }

  draw() {
    if (!this.info) return;
    $('devices').replaceChildren(...this.list().map((d) => {
      const what = [OS[d.os], d.here ? '提供这个网页的电脑' : d.port === 47800 ? d.host : `${d.host}:${d.port}`, d.password != null && '已记住密码'].filter(Boolean);
      const row = el('div', { class: 'setting', style: 'padding:0;gap:0' },
        el('button', { class: 'device', onclick: () => this.open(d) },
          el('i', { class: d.online ? 'dot on' : 'dot', title: d.online ? '在线' : '没有搜到' }),
          el('span', { class: 'who' }, el('strong', {}, d.name), el('span', { class: 'dim small' }, what.join(' · '))),
          el('span', { class: 'tag' }, '连接')));
      if (this.saved.some((x) => this.same(x, d))) {
        row.append(el('button', { class: 'quiet small', title: '忘掉这台电脑和它的密码', onclick: () => this.forget(d) }, '忘记'));
      }
      return row;
    }));
  }

  forget(d) {
    this.saved = this.saved.filter((x) => !this.same(x, d));
    store.set('devices', this.saved);
    this.draw();
  }

  /** What is worth keeping of a device one was connected to. */
  remember(d) {
    const { here, id, name, os, host, port, display, native, password } = d;
    this.saved = [{ here, id, name, os, host, port, display, native, password }, ...this.saved.filter((x) => !this.same(x, d))].slice(0, 24);
    store.set('devices', this.saved);
    this.draw();
  }

  open(d) {
    if (d.password != null) return this.s.connect(d, d.password, true);
    this.ask(d);
  }

  /** `why`: what was wrong with the last one. */
  ask(d, why) {
    const box = $('password'), field = $('password-text');
    $('password-title').textContent = `连接 ${d.name}`;
    $('password-why').textContent = why ?? '';
    $('password-why').hidden = !why;
    field.value = '';
    box.returnValue = '';
    // Not at once: Safari colours what is around the page by what it sees at the edges, and would
    // keep the grey this dialog puts there.
    box.onclose = () => box.returnValue === 'yes' && setTimeout(() => this.s.connect(d, field.value, $('password-keep').checked), 60);
    box.showModal();
    field.focus();
  }

  trouble(text) {
    $('trouble').textContent = text ?? '';
    $('trouble').hidden = !text;
  }

  // ---- settings ----

  /** `can`: the engine's; `stream`: the choices (session_ui::stream_options_json). */
  drawSettings(can, stream) {
    const { s } = this, v = s.settings;
    const row = (label, note, control) => el('label', { class: 'setting' }, el('span', {}, label, note ? el('small', {}, note) : null), control);
    const keep = (key, value) => {
      v[key] = value;
      s.saveSettings();
    };
    const choice = (key, list, number) => el('select', { onchange: (e) => {
      keep(key, number ? Number(e.target.value) : e.target.value);
      this.drawSettings(can, stream);
    } }, ...list.map(([id, label, off]) => el('option', { value: id, selected: v[key] === id, disabled: !!off }, label)));
    const flag = (key, off) => el('input', { type: 'checkbox', checked: !!v[key] && !off, disabled: !!off, onchange: (e) => keep(key, e.target.checked) });
    const rows = [
      row('画质', null, choice('quality', stream.qualities.map((q) => [q.id, q.label]))),
      v.quality === 'Custom' && row('码率（Mbit/s）', null, el('input', { type: 'number', min: 1, max: 400, value: v.custom_mbps, onchange: (e) => keep('custom_mbps', Math.min(400, Math.max(1, Math.round(e.target.value) || 80))) })),
      row('帧率上限', null, choice('fps', stream.fps_choices.map((f) => [f, `${f} fps`]), true)),
      row('传输分辨率上限', '对方显卡跟不上时再降低', choice('max_resolution', stream.resolutions.map((r) => [r.id, r.label]))),
      row('编码', can.hevc ? null : '这个浏览器不能解码 HEVC，用 H.264', choice('codec', stream.codecs.map((c) => [c.id, c.label, c.id === 'Hevc' && !can.hevc]))),
      row('局部更新', can.regions ? '控制 Mac 时只传屏幕上变化的部分' : '这个浏览器用不了（需要 WebGPU 或 WebGL 2）', flag('regions', !can.regions)),
      row('4:4:4 色彩', can.regions_444 || can.hevc_444 ? '彩色文字更清晰，占用更多带宽' : '这个浏览器拿不到完整的色彩', flag('chroma_444', !can.regions_444 && !can.hevc_444)),
      row('声音', null, flag('audio')),
      row('剪贴板同步', null, flag('clipboard')),
      row('Ctrl 与 ⌘ 互换', '控制另一种系统的电脑时，复制粘贴仍按自己的习惯', el('input', { type: 'checkbox', checked: !!v.swap_ctrl_cmd, onchange: (e) => {
        // As a whole: what was mapped key by key in a session (「外设」) goes with it.
        v.key_map = null;
        keep('swap_ctrl_cmd', e.target.checked);
      } })),
      row('显示统计', null, flag('show_stats')),
    ];
    if (s.coarse) {
      const t = s.touch;
      const pick = (key, list) => el('select', { onchange: (e) => {
        t[key] = JSON.parse(e.target.value);
        s.saveTouch();
      } }, ...list.map(([id, label]) => el('option', { value: JSON.stringify(id), selected: t[key] === id }, label)));
      rows.push(
        row('触摸方式', null, pick('mode', [['trackpad', '当触控板用'], ['direct', '点哪里就是哪里']])),
        row('指针速度', null, pick('sensitivity', [[0.6, '慢'], [1, '适中'], [1.5, '快'], [2.2, '很快']])),
        row('双指滚动', null, pick('natural', [[true, '画面跟着手指走'], [false, '反方向']])),
      );
    }
    const has = !!store.get('privacy');
    rows.push(el('div', { class: 'setting' }, el('span', {}, '隐私屏图片', el('small', {}, has ? '开启隐私屏时，对方屏幕显示你选的图片' : '开启隐私屏时，对方屏幕显示黑屏')),
      el('button', { onclick: () => s.pickPrivacy() }, has ? '更换…' : '选择…'), has ? el('button', { onclick: () => s.clearPrivacy() }, '恢复黑屏') : null));
    $('settings').replaceChildren(...rows.filter(Boolean));
  }
}
