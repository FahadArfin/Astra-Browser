(() => {
  const article = document.querySelector("article");
  const heading = article?.querySelector("h1");
  if (!heading || article.isContentEditable || article.querySelector("[data-astra-reading]")) return;
  const words = article.textContent.trim().match(/\S+/gu)?.length ?? 0;
  if (words < 220) return;
  const note = document.createElement("p");
  note.dataset.astraReading = "true";
  note.textContent = Math.ceil(words / 220) + " min read";
  note.style.cssText = "font: 500 14px/1.5 system-ui; margin: 0.5em 0 1em; opacity: .8";
  heading.after(note);
})();
