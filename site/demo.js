'use strict';
const $ = selector => document.querySelector(selector);
const reduced = matchMedia('(prefers-reduced-motion: reduce)');
const menu = $('#menu-toggle'), nav = $('#navigation');
function setMenu(open) {
  menu.setAttribute('aria-expanded', String(open));
  nav.classList.toggle('open', open);
}
menu.addEventListener('click', () => {
  const opening = menu.getAttribute('aria-expanded') !== 'true';
  setMenu(opening);
  if (opening) nav.querySelector('a').focus({preventScroll:true});
});
nav.addEventListener('click', () => setMenu(false));
document.addEventListener('keydown', event => {
  if (event.key === 'Escape' && nav.classList.contains('open')) {
    setMenu(false);
    menu.focus();
  }
});
function closeOutside(event) {
  if (!nav.contains(event.target) && !menu.contains(event.target)) setMenu(false);
}
document.addEventListener('click', closeOutside);
document.addEventListener('focusin', closeOutside);
matchMedia('(max-width: 960px)').addEventListener('change', () => setMenu(false));
const steps = [...document.querySelectorAll('#start li button')];
const scene = $('.scene'), rig = $('.rig'), handle = $('#play');
const hint = $('#explain'), phrase = $('#phrase');
const examples = {
  chat: {title: 'Чат команды', prefix: 'Коллеги, добрый день. ', draft: 'Давайте встретимся в Zoom в пятницу.',
    edit: 'Предлагаю созвониться в Zoom в пятницу.',
    en: 'Let’s meet on Zoom on Friday.', enPrefix: 'Hi team. '},
  mail: {title: 'Письмо клиенту', prefix: 'Анна, добрый день. ', draft: 'Пришлю смету завтра до обеда.',
    edit: 'Отправлю вам смету завтра до обеда.',
    en: 'I’ll send the estimate by noon tomorrow.', enPrefix: 'Hello Anna. '},
  note: {title: 'Задачи на неделю', prefix: '• ', draft: 'Обновить инструкцию в GitHub.',
    edit: 'Обновить документацию на GitHub.',
    en: 'Update the guide on GitHub.', enPrefix: '• '}
};
const contexts = [...document.querySelectorAll('[data-scene]')];
let current = examples.chat;
let timer, drag, x = 0, y = 0, moved = false;
function show(buttons, selected) {
  buttons.forEach((button, i) => button.setAttribute('aria-pressed', String(i === selected)));
}
function play(mode = 'dictate') {
  clearTimeout(timer);
  const dest = $('#inserted');
  const sentence = mode === 'dictate' ? current.draft : current[mode];
  $('#destination').textContent = current.title;
  $('#prefix').textContent = mode === 'en' ? current.enPrefix : current.prefix;
  $('#state').textContent = mode === 'en' ? 'Перевод' : mode === 'edit' ? 'Правка' : 'Диктовка';
  dest.textContent = '';
  scene.classList.add('speaking');
  toggle();
  phrase.replaceChildren();
  const finish = () => {
    dest.textContent = sentence;
    $('#state').textContent = 'Вставлено';
    scene.classList.remove('speaking');
    toggle();
  };
  if (reduced.matches) {
    phrase.textContent = sentence;
    finish();
    return;
  }
  const words = sentence.split(' ');
  function next() {
    const word = document.createElement('span');
    word.textContent = words.shift();
    phrase.append(word);
    if (words.length) {
      phrase.append(' ');
      timer = setTimeout(next, 310);
    } else timer = setTimeout(finish, 580);
  }
  next();
}
contexts.forEach((button, index) => {
  button.onclick = () => {
    current = examples[button.dataset.scene];
    show(contexts, index);
    replay();
  };
});
function move(left, top) {
  const maxX = Math.max(0, (scene.clientWidth - rig.offsetWidth) / 2 - 3);
  const maxY = Math.max(0, (scene.clientHeight - rig.offsetHeight) / 2 - 6);
  x = Math.max(-maxX, Math.min(maxX, left));
  y = Math.max(-maxY, Math.min(maxY, top));
  if (width && (!scene.classList.contains('speaking') || reduced.matches)) render(0);
  rig.style.transform = !x && !y ? '' : 'translate(' + x + 'px,' + y + 'px)';
}
handle.onpointerdown = e => {
  if (!e.isPrimary || e.button !== 0) return;
  drag = {id:e.pointerId, startX:e.clientX, startY:e.clientY, x, y};
  moved = false;
  e.target.setPointerCapture(e.pointerId);
};
handle.onpointermove = e => {
  if (!drag || drag.id !== e.pointerId) return;
  const dx = e.clientX-drag.startX, dy = e.clientY-drag.startY;
  if (!moved && Math.hypot(dx,dy) < 4) return;
  moved = true;
  move(drag.x+dx,drag.y+dy);
};
handle.onlostpointercapture = () => { drag = null; };
handle.onkeydown = e => {
  const delta = {ArrowLeft:[-24,0],ArrowRight:[24,0],ArrowDown:[0,14],ArrowUp:[0,-14]}[e.key];
  if (!delta) return;
  e.preventDefault();
  move(x+delta[0],y+delta[1]);
};
const pin = $('#pin'), fold = $('#fold');
function unfold() {
  rig.classList.remove('folded');
  fold.setAttribute('aria-pressed','false');
  fold.textContent = 'Свернуть текст';
}
function replay() {
  if (!rig.classList.contains('pinned')) move(0,0);
  unfold();
  hint.textContent = 'Демо без микрофона · Островок можно двигать';
  play();
}
handle.addEventListener('click', e => {
  if (moved && e.detail) e.stopPropagation();
  moved = false;
}, true);
$('#mic').onclick = replay;
$('#tack').onclick = () => pin.click();
$('#appearance').onclick = e => {
  const compact = handle.classList.toggle('compact');
  e.currentTarget.setAttribute('aria-pressed',String(compact));
  move(x,y);
  hint.textContent = 'В настройках внешнего вида можно изменить размер, прозрачность и тему.';
};
$('#translate').onclick = () => {
  unfold();
  hint.textContent = 'Пример перевода. В программе сначала выберите модель перевода.';
  play('en');
};
$('#edit').onclick = () => {
  unfold();
  hint.textContent = 'Пример правки. Стиль можно задать в сценарии приложения.';
  play('edit');
};
$('#repeat').onclick = replay;
fold.onclick = () => {
  if (rig.classList.contains('folded')) {
    unfold();
    hint.textContent = 'Черновик снова виден. Демо работает без микрофона.';
  } else {
    rig.classList.add('folded');
    fold.setAttribute('aria-pressed','true');
    fold.textContent = 'Показать текст';
    hint.textContent = 'Текст скрыт. В приложении диктовка продолжается.';
  }
};
pin.onclick = () => {
  const pinned = rig.classList.toggle('pinned');
  pin.setAttribute('aria-pressed', String(pinned));
  $('#tack').setAttribute('aria-pressed', String(pinned));
  pin.textContent = pinned ? 'Открепить' : 'Закрепить';
  hint.textContent = pinned ? 'Позиция сохранится при повторе. Островок можно передвигать.' : 'При повторе островок вернётся в центр примера.';
};
steps.forEach((btn, i) => btn.onclick = () => {
  show(steps, i);
  $('#open-step').href = $('#shot').src = 'media/' + ['quick-mic','examples','quick-success'][i] + '.png';
  $('#shot').alt = btn.textContent;
  $('#start figcaption').textContent = [
    'Откройте Molvi Flow через «Пуск». Установите GigaAM v4 (≈ 243 МБ).',
    'Проверьте замену терминов без записи с микрофона.',
    'Прочитайте фразу из мастера и сравните с результатом.'
  ][i];
});
const canvas = $('canvas'), ctx = canvas.getContext('2d');
const waveInk = getComputedStyle(scene).getPropertyValue('--accent').trim();
let width, height, previous = -100, raf, visible = false;
function resize() {
  if (!canvas.clientWidth) return;
  const scale = Math.min(window.devicePixelRatio || 1, 2);
  move(x,y);
  width = canvas.clientWidth;
  height = canvas.clientHeight;
  canvas.width = width * scale;
  canvas.height = height * scale;
  ctx.setTransform(scale, 0, 0, scale, 0, 0);
  render(0);
}
function render(t) {
  ctx.clearRect(0, 0, width, height);
  // Two unequal traces flank the island. Freeze the trace when the text lands.
  const gap = handle.offsetWidth / 2 + 12;
  const center = width/2 + x;
  const row = height/2 + 34 + y;
  ctx.lineWidth = 2;
  ctx.lineCap = 'round';
  ctx.strokeStyle = waveInk;
  for (const side of [-1, 1]) {
    const span = (side < 0 ? center : width-center) - gap;
    if (span < 12) continue;
    const spacing = span < 88 ? 4 : 5;
    for (let d=0; d<span; d+=spacing) {
      const u = d / span;
      const pos = center + side*(d+gap);
      const envelope = Math.sin(Math.PI * u) * (1 - .5*u);
      const level = Math.sin(d*.27 + t*4 + side) * .28 + Math.cos(d*.12 - t*3) * .22;
      const h = 1 + envelope * Math.min(height*.32,span*.48,height-row-4) * (.55 + level);
      ctx.globalAlpha = .32 + .65*envelope;
      ctx.beginPath();
      ctx.moveTo(pos, row-h);
      ctx.lineTo(pos, row+h);
      ctx.stroke();
    }
  }
  ctx.globalAlpha = 1;
}
function tick(time) {
  if (time - previous >= 40) { previous = time; render(time/1000); }
  raf = requestAnimationFrame(tick);
}
function toggle() {
  cancelAnimationFrame(raf);
  if (!visible || document.hidden) return;
  if (reduced.matches || !scene.classList.contains('speaking')) render(0);
  else raf = requestAnimationFrame(tick);
}
new IntersectionObserver(([entry]) => { visible = entry.isIntersecting; toggle(); }).observe(canvas);
document.addEventListener('visibilitychange', toggle);
reduced.addEventListener('change', () => { toggle(); play(); });
new ResizeObserver(resize).observe(canvas);
resize();
play();

const tourButtons = [...document.querySelectorAll('.tour-controls button')];
tourButtons.forEach((button, index) => button.addEventListener('click', () => {
  show(tourButtons, index);
  const image = $('#tour-shot');
  image.src = $('#zoom').href = 'media/' + button.dataset.image + '.png';
  image.alt = button.textContent;
  $('#tour-note').textContent = button.dataset.caption;
}));
