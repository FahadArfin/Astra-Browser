const scene = document.querySelector('#scene');
scene.addEventListener('click', () => {
  const dawn = document.querySelector('.hero').classList.toggle('dawn');
  scene.setAttribute('aria-pressed', String(dawn));
  scene.setAttribute('aria-label', dawn ? 'Switch to Alpine night' : 'Switch to Alpine dawn');
  scene.querySelector('use').setAttribute('href', dawn ? '#moon' : '#sun');
  scene.querySelector('span').textContent = dawn ? 'Alpine dawn' : 'Alpine night';
});
const previews = document.querySelectorAll('[data-view]');
const descriptions = {
  'new-tab': 'Astra’s new tab page with a mountain lake and quick links',
  settings: 'Choose a theme, pick an accent and preview it in Settings',
  performance: 'Set a sleep delay and choose which sites to keep awake'
};
for (const button of previews) {
  button.addEventListener('click', () => {
    const image = document.querySelector('#preview');
    image.alt = descriptions[button.dataset.view];
    image.src = 'assets/' + button.dataset.view + '.png';
    for (const option of previews) option.setAttribute('aria-pressed', String(option === button));
  });
}