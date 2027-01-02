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
        text('.dealCardGridV2__priceRow > :first-child'), store:text('[data-qa="deal-card-store"]')});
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
      if (d.price) card.append(el("b",d.price));
      if (d.store) card.append(el("span",d.store));
      card.append(el("a","Comments & voting",{href:d.path+"#commentsSection"}));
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
