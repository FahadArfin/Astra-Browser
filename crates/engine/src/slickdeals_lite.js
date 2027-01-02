((finalAttempt) => {
  "use strict";
  if (window !== top || !/^https:\/\/(www\.)?slickdeals\.net\/$/.test(location.href)
      || !document.body) return false;
  if (document.querySelector("#astra-lite #astra-more")) return true;
  const el = (tag, text, attrs = {}) => {
    const node = document.createElement(tag);
    if (text) node.textContent = text;
    for (const [name, value] of Object.entries(attrs)) node.setAttribute(name, value);
    return node;
  };
  const full = el("a", "Full site", {id:"astra-full", href:"/?astra=full"});
  const safeDeal = path => typeof path === "string" && /^\/f\/\d+[-a-zA-Z0-9_]*$/.test(path);
  // Compare single, fixed USD prices only. A bundle or "from" price may
  // describe a different quantity or variant than the list price.
  function cents(value) {
    if (!/^\$(?:\d+|\d{1,3}(?:,\d{3})+)(?:\.\d{1,2})?$/.test(value)) return;
    const amount = Math.round(Number(value.slice(1).replaceAll(",", "")) * 100);
    if (Number.isSafeInteger(amount)) return amount;
  }
  function extract() {
    const deals = new Map();
    for (const item of document.querySelectorAll('li[data-item-type="deal"]')) {
      const a = item.querySelector('a[data-qa="deal-card-title"]');
      const path = a?.getAttribute("href")?.split(/[?#]/)[0];
      const title = a?.textContent.trim().slice(0, 220);
      if (!title || !safeDeal(path)) continue;
      const img = item.querySelector('img[data-qa="deal-card-image"]');
      const src = img?.srcset.split(",").find(s => / (200|300)w\s*$/.test(s))?.trim().split(" ")[0] || img?.src;
      const image = /^https:\/\/static\.slickdealscdn\.com\/attachment\//.test(src) ? src : "";
      const text = selector => item.querySelector(selector)?.textContent.trim().replace(/\s+/g, " ").slice(0, 70);
      deals.set(path, {path, title, image, price:text('[data-qa="deal-card-price"]') ||
        text('.dealCardGridV2__priceRow > :first-child'), store:text('[data-qa="deal-card-store"]'),
        original:text('[data-qa="deal-card-original-price"]'),
        comments:text('[data-qa="deal-card-comments-count"]')});
      if (deals.size === 250) break;
    }
    return [...deals.values()];
  }
  const deals = extract();
  if (!deals.length) {
    if (finalAttempt) location.replace(full.href);
    return;
  }
  const sheet = new CSSStyleSheet();
  sheet.replaceSync([
    ":root{color-scheme:light dark;font:15px/1.45 system-ui;background:light-dark(#f2f5fa,#121721);color:light-dark(#16243c,#edf2ff);--paper:light-dark(white,#1e2634);--accent:light-dark(#075cba,#95caff)}",
    "body{margin:0}main{max-width:1240px;padding:24px;margin:auto}a{color:inherit;text-decoration:none}a:hover{text-decoration:underline}",
    "header,form,nav,footer{display:flex;align-items:center;gap:16px;flex-wrap:wrap}header{margin-bottom:22px}strong{font-size:22px;color:var(--accent)}",
    "form{flex:1;min-width:min(280px,100%);gap:6px}input,button{font:inherit;border-radius:24px;border:1px solid #8886;padding:9px 16px;background:var(--paper);color:inherit}input{flex:1;min-width:0}button{cursor:pointer}button:hover{border-color:var(--accent)}",
    "nav{font-size:14px;margin:12px 0;color:var(--accent)}nav a{max-width:160px;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}",
    "#astra-sections{gap:4px;border-bottom:1px solid #8885;flex-wrap:nowrap;overflow-x:auto;color:inherit;font-size:15px}#astra-sections>*{padding:10px 15px;white-space:nowrap;flex-shrink:0;border-bottom:3px solid transparent;max-width:none}#astra-sections [aria-current]{color:var(--accent);border-color:currentColor;font-weight:650}#astra-sections a:hover{color:var(--accent);text-decoration:none;border-color:currentColor}#astra-login{padding:8px 17px;background:var(--accent);color:var(--paper);border-radius:24px;font-weight:600}#astra-recent:empty{display:none}",
    "ul{list-style:none;padding:0;display:grid;grid-template-columns:repeat(auto-fill,minmax(min(218px,100%),1fr));gap:16px}",
    "li{background:var(--paper);border-radius:16px;padding:14px;display:flex;flex-direction:column;gap:10px}li>a:first-child{flex:1;font-weight:600}img{width:100%;height:158px;object-fit:contain;background:white;border-radius:10px;display:block;margin-bottom:12px}",
    ".prices{display:flex;gap:7px;align-items:baseline;flex-wrap:wrap;font-variant-numeric:tabular-nums}.prices s{opacity:.72;font-size:14px}.saving{font-size:13px;font-weight:650;color:light-dark(#006441,#89f2c4);background:light-dark(#e0f7ed,#103e32);border-radius:7px;padding:3px 8px;align-self:flex-start}",
    ".comments{display:flex;gap:8px;align-items:center;justify-content:space-between;border-radius:10px;color:var(--accent);font-weight:600;font-size:14px;cursor:pointer;padding:9px 12px}.comments:after{content:'›';font-size:20px;line-height:1}.comments:hover{background:light-dark(#eef5ff,#27374b)}",
    "dialog{border:1px solid #8886;border-radius:20px;width:min(520px,88vw);padding:0;background:var(--paper);color:inherit;box-shadow:0 16px 70px #0005}dialog::backdrop{background:#04081288}dialog header{justify-content:space-between;padding:14px 20px;margin:0}dialog button{cursor:pointer}dialog h2{font-size:17px;margin:0}dialog h3{font-size:15px;margin:0 0 14px}dialog section{overflow:auto;overscroll-behavior:contain;max-height:56vh;padding:0 20px;overflow-wrap:anywhere}dialog article{border-top:1px solid #8885;padding:14px 0}dialog article b{font-size:14px}dialog p{margin:6px 0;white-space:pre-wrap}dialog footer{border-top:1px solid #8885;color:var(--accent);font-weight:600}",
    "b{color:var(--accent);font-size:18px}li a:last-child{font-size:13px;opacity:.86}footer{justify-content:center;padding:18px}"
  ].join("\n"));
  const root = el("main", "", {id:"astra-lite"});
  const header = el("header");
  const search = el("form", "", {action:"/search", method:"get", role:"search"});
  search.append(el("input", "", {name:"q", type:"search", placeholder:"Search deals", "aria-label":"Search deals", required:""}));
  for (const [name,value] of Object.entries({searcharea:"deals", searchin:"first", isUserSearch:1, searchtype:"normal", "filters[forum][]":0}))
    search.append(el("input","",{type:"hidden",name,value}));
  search.append(el("button","Search"));
  header.append(el("strong","Slickdeals Lite"), search);
  if (document.querySelector('[data-qa="header-icon-link-sign-up-/-log-in"]')) {
    header.append(el("a","Sign in",{id:"astra-login",href:"/login/"}));
  }
  header.append(full);
  const sections = el("nav","",{id:"astra-sections","aria-label":"Browse Slickdeals"});
  sections.append(el("span","Frontpage",{"aria-current":"page"}));
  for (const [id,label,href] of [
    ["popular","Popular","/deals/"],
    ["hot","Hot Deals","/forums/forumdisplay.php?f=9"],
    ["for-you","For You","/for-you/"],
    ["forums","Forums","/forums/"]
  ]) sections.append(el("a",label,{id:"astra-"+id,href}));
  const recent = el("nav","",{id:"astra-recent","aria-label":"Recently opened deals"});
  const key = "astra.recentDeals.v1";
  function historyRow(deal) {
    recent.replaceChildren();
    try {
      let rows = JSON.parse(sessionStorage.getItem(key) || "[]").filter(d =>
        safeDeal(d?.path) && typeof d.title === "string" && d.title.length <= 220 && d.path !== deal?.path).slice(0,8);
      if (deal) {
        rows.unshift({path:deal.path,title:deal.title});
        rows = rows.slice(0,8);
        sessionStorage.setItem(key,JSON.stringify(rows));
      }
      if (!rows.length) return;
      recent.append("Recent");
      for (const row of rows) recent.append(el("a",row.title,{href:row.path,title:row.title}));
      const clear = el("button","Clear");
      clear.onclick = () => {sessionStorage.removeItem(key);recent.replaceChildren();};
      recent.append(clear);
    } catch { /* Browsing works with storage disabled. */ }
  }
  const list = el("ul"), footer = el("footer"), more = el("button","Show more",{id:"astra-more"});
  footer.append(more,el("a","Next page",{href:"/?page=2"}));
  root.append(header, sections, recent, list, footer);
  const preview = el("dialog","",{"aria-labelledby":"discussion-title"});
  const bar = el("header"), close = el("button","Close");
  const heading = el("h2","Comments",{id:"discussion-title"});
  const panel = el("section","",{"aria-live":"polite",tabindex:"0"});
  const thread = el("a","Open full discussion →"), actions = el("footer");
  bar.append(heading,close);
  actions.append(thread);
  preview.append(bar,panel,actions);
  root.append(preview);
  let pending;
  close.onclick = () => preview.close();
  preview.onclick = event => {
    if (event.target !== preview) return;
    const r = preview.getBoundingClientRect();
    if (event.clientX < r.left || event.clientX > r.right || event.clientY < r.top || event.clientY > r.bottom) preview.close();
  };
  preview.onclose = () => {
    if (preview.open) return;
    pending?.abort();
    pending = null;
    panel.replaceChildren();
  };
  async function showComments(d, label) {
    pending?.abort();
    const request = pending = new AbortController();
    heading.textContent = label;
    thread.href = d.path + "#commentsSection";
    const status = el("p","Loading comments…");
    panel.replaceChildren(el("h3",d.title),status);
    preview.showModal();
    panel.scrollTop = 0;
    const timer = setTimeout(() => request.abort(),8000);
    try {
      const response = await fetch(d.path,{mode:"same-origin",signal:request.signal});
      if (!response.ok || !response.headers.get("content-type")?.includes("text/html")) throw Error();
      const reader = response.body.getReader(), decoder = new TextDecoder();
      let size = 0, html = "";
      for (;;) {
        const {value,done} = await reader.read();
        if (done) break;
        size += value.length;
        if (size > 3 * 1024 * 1024) { request.abort(); throw Error(); }
        html += decoder.decode(value,{stream:true});
      }
      if (pending !== request || !preview.open) return;
      // Keep remote markup inert. Only plain text crosses into the live document.
      const template = el("template");
      template.innerHTML = html + decoder.decode();
      const section = template.content.querySelector("#commentsSection, [data-qa=ddp-comments-section]");
      let displayed = 0;
      for (const row of section?.querySelectorAll(".commentsThreadedCommentV2__parentComment") || []) {
        const block = row.querySelector(".commentContentHtmlBlock");
        if (!block) continue;
        for (const node of block.querySelectorAll("script,style,blockquote")) node.remove();
        for (const br of block.querySelectorAll("br")) br.replaceWith("\n");
        const body = block.textContent.trim();
        if (!body) continue;
        const author = row.querySelector(".commentsThreadedCommentAuthorV2__username, .commentsThreadedCommentV2__author")?.textContent.trim();
        const comment = el("article");
        if (author) comment.append(el("b",author.slice(0,80)));
        comment.append(el("p",body.length > 1200 ? body.slice(0,1200)+"…" : body));
        panel.append(comment);
        if (++displayed === 8) break;
      }
      if (displayed) status.remove();
      else status.textContent = d.comments === "0" ? "No comments yet. Start the discussion." : "Open the full discussion to read comments.";
    } catch {
      if (pending === request) status.textContent = "Preview unavailable. Open the full discussion below.";
    } finally {
      clearTimeout(timer);
      if (pending === request) pending = null;
    }
  }
  let count = 0;
  const observer = new IntersectionObserver(entries => {
    if (entries.some(e => e.isIntersecting)) reveal();
  }, {rootMargin:"320px"});
  function reveal() {
    const end = Math.min(count+24,deals.length);
    while (count < end) {
      const d = deals[count++];
      const card = el("li","",{"data-qa":"frontpage-feed-item","data-item-type":"deal"});
      const link = el("a",d.title,{href:d.path,"data-qa":"deal-card-title"});
      if (d.image) link.prepend(el("img","",{alt:"",loading:"lazy",decoding:"async",src:d.image}));
      card.append(link);
      if (d.price) {
        const prices = el("div","",{class:"prices"});
        prices.append(el("b",d.price));
        const was = cents(d.original), now = cents(d.price);
        if (was > now) prices.append(el("s",d.original,{"aria-label":"Original price "+d.original}));
        card.append(prices);
        if (was > now) {
          const percent = Math.min(now ? 99 : 100, Math.round((was-now)*100/was));
          card.append(el("span",(percent ? percent+"% off · " : "")+"Save $"+((was-now)/100).toFixed(2),{class:"saving"}));
        }
      }
      if (d.store) card.append(el("span",d.store));
      const label = d.comments ? d.comments + (d.comments === "1" ? " comment" : " comments") : "Comments";
      const button = el("button",label,{class:"comments","aria-haspopup":"dialog"});
      button.onclick = () => showComments(d,label);
      card.append(button);
      const remember = e => {if (e.target.closest("a") && e.button <= 1) historyRow(d);};
      card.onclick = card.onauxclick = remember;
      list.append(card);
    }
    if (count === deals.length) {observer.disconnect();more.hidden = true;}
  }
  more.onclick = reveal;
  document.adoptedStyleSheets = [sheet];
  document.head.replaceChildren(el("title","Slickdeals Lite"),el("meta","",{name:"viewport",content:"width=device-width,initial-scale=1"}));
  document.body.replaceWith(el("body"));
  document.body.append(root);
  historyRow();
  window.addEventListener("pageshow", () => historyRow());
  reveal();
  observer.observe(more);
  return true;
})
