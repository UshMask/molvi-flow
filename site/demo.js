'use strict';
const $ = selector => document.querySelector(selector);
const reduced = matchMedia('(prefers-reduced-motion: reduce)');
const steps = [...document.querySelectorAll('li button')];
const scene = $('#demo'), rig = $('.rig'), handle = $('#play');
const hint = $('#explain'), phrase = $('#phrase');
const sample = 'Перенеси встречу в Zoom на пятницу.';
let timer, drag, x = 0, y = 0, moved = false;
function show(buttons, selected) {
  buttons.forEach((button, i) => button.setAttribute('aria-pressed', String(i === selected)));
}
function play(sentence = sample) {
  clearInterval(timer);
  phrase.replaceChildren();
  const words = sentence.split(' ');
  function next() {
    const word = document.createElement('span');
    word.textContent = words.shift();
    phrase.append(word);
    if (words.length) phrase.append(' ');
    else clearInterval(timer);
  }
  if (reduced.matches) phrase.textContent = sentence;
  else {
    timer = setInterval(next, 320);
    next();
  }
}
function move(left, top) {
  const maxX = Math.max(0, (scene.clientWidth - rig.offsetWidth) / 2 - 6);
  const maxY = Math.max(0, (scene.clientHeight - rig.offsetHeight) / 2 - 6);
  x = Math.max(-maxX, Math.min(maxX, left));
  y = Math.max(-maxY, Math.min(maxY, top));
  rig.style.transform = 'translate(' + x + 'px,' + y + 'px)';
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
  hint.textContent = 'Демо без микрофона. Потяните островок за любую кнопку.';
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
  play('Move the Zoom meeting to Friday.');
};
$('#edit').onclick = () => {
  unfold();
  hint.textContent = 'Пример вежливой просьбы. Стиль правки можно задать в сценарии.';
  play('Перенесите, пожалуйста, встречу на пятницу.');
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
  $('#shot').src = 'media/' + ['quick-mic','examples','quick-success'][i] + '.png';
  $('#shot').alt = btn.textContent;
  $('#start figcaption').textContent = btn.textContent;
});
const canvas = $('canvas'), ctx = canvas.getContext('2d');
const draft = $('.draft');
let width, height, previous = -100, raf, visible = false;
function resize() {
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
  const y = height * .54;
  const glow = ctx.createRadialGradient(width/2, y, 0, width/2, y, width*.49);
  glow.addColorStop(0, '#2eb7a636');
  glow.addColorStop(.68, '#20678118');
  glow.addColorStop(1, '#11243500');
  ctx.save();
  ctx.translate(0,y);
  ctx.scale(1, height / width);
  ctx.translate(0,-y);
  ctx.fillStyle = glow;
  ctx.fillRect(0, y-width, width, 2*width);
  ctx.restore();
  draft.style.setProperty('--pulse',.72+.26*Math.cos(t*3));
  const spacing = width < 600 ? 5 : 7;
  ctx.lineWidth = width < 600 ? 2 : 2.8;
  ctx.lineCap = 'round';
  for(let n=0; n*spacing < width/2; n++) {
    const x = n*spacing, p = 2*x/width;
    const a = Math.sin(p*15-t*.9) * Math.sin(p*10+t*.54);
    const b = (.46+.54*Math.pow(Math.sin(n*2.39+t*1.6),2));
    const env = Math.pow(1-p,.74);
    const fade = Math.max(0, Math.min(1, (x - Math.min(width * .29, 110)) / 65));
    const size = 1+height*.45*env*(.2+.8*Math.abs(a))*b*fade;
    ctx.strokeStyle = 'rgba('+Math.round(99-42*p)+', '+Math.round(244-58*p)+', 222,' + (.02+env*.89*fade) + ')';
    for (const sign of [-1,1]) {
      ctx.beginPath();
      ctx.moveTo(width/2+x*sign, y-size);
      ctx.lineTo(width/2+x*sign, y+size);
      ctx.stroke();
    }
  }
}
function tick(time) {
  if (time - previous >= 40) { previous = time; render(time/1000); }
  raf = requestAnimationFrame(tick);
}
function toggle() {
  cancelAnimationFrame(raf);
  if (!visible || document.hidden) return;
  if (reduced.matches) render(0);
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
  image.alt = button.firstChild.textContent;
}));
