const EASE = 'cubic-bezier(0.25, 0.8, 0.25, 1)';
const STORAGE_PREFIX = 'starlight-synced-tabs__';
const bound = new WeakSet<Element>();
const reducedMotion = () => matchMedia('(prefers-reduced-motion: reduce)').matches;

type TabsEl = HTMLElement & {
  switchTab?: (tab: HTMLElement, index: number, shouldSync?: boolean) => void;
};

/** Publishes `--rg-ind-x` and `--rg-ind-w` for the sliding underline indicator. */
function trackUnderline(track: HTMLElement, getActive: () => HTMLElement | null): () => void {
  const measure = () => {
    const active = getActive();
    if (!active || active.offsetWidth === 0) return;
    track.style.setProperty('--rg-ind-x', `${active.offsetLeft}px`);
    track.style.setProperty('--rg-ind-w', `${active.offsetWidth}px`);
    if (!track.dataset.ind) {
      track.dataset.ind = 'init';
      requestAnimationFrame(() =>
        requestAnimationFrame(() => {
          track.dataset.ind = 'ready';
        }),
      );
    }
  };
  new ResizeObserver(measure).observe(track);
  measure();
  return measure;
}

/** Filters right-sidebar TOC links pointing at headings inside hidden tab panels. */
function syncTocVisibility() {
  const hiddenIds = new Set<string>();
  document
    .querySelectorAll<HTMLElement>('starlight-tabs > [role="tabpanel"][hidden] [id]')
    .forEach((el) => {
      if (el.id) hiddenIds.add(el.id);
    });
  document
    .querySelectorAll<HTMLAnchorElement>('.right-sidebar-panel starlight-toc a[href^="#"]')
    .forEach((link) => {
      const id = decodeURIComponent(link.getAttribute('href')?.slice(1) || '');
      const item = link.closest('li');
      if (item) item.hidden = hiddenIds.has(id);
    });
}

function initTabs(tabs: HTMLElement) {
  const list = tabs.querySelector<HTMLElement>('[role="tablist"]');
  if (!list) return;
  const activeTab = () => list.querySelector<HTMLElement>('[role="tab"][aria-selected="true"]');
  const updateInd = trackUnderline(list, activeTab);

  let current = activeTab();
  let height = tabs.offsetHeight;
  let anim: Animation | undefined;

  new ResizeObserver(() => {
    if (!anim) height = tabs.offsetHeight;
  }).observe(tabs);

  new MutationObserver(() => {
    const next = activeTab();
    if (!next || next === current) return;
    current = next;
    updateInd();
    syncTocVisibility();

    const from = anim ? tabs.getBoundingClientRect().height : height;
    anim?.cancel();
    const to = tabs.offsetHeight;
    height = to;
    if (reducedMotion() || to === 0) return;

    const panel = Array.from(tabs.children).find(
      (c): c is HTMLElement => c instanceof HTMLElement && c.matches('[role="tabpanel"]:not([hidden])'),
    );
    panel?.animate(
      [
        { opacity: 0, transform: 'translateY(4px)' },
        { opacity: 1, transform: 'none' },
      ],
      { duration: 220, easing: EASE },
    );

    const rect = tabs.getBoundingClientRect();
    const visible = rect.bottom > 0 && rect.top < window.innerHeight;
    if (!visible || from === 0 || Math.abs(from - to) < 1) return;

    tabs.style.overflow = 'clip';
    const currentAnim = tabs.animate([{ height: `${from}px` }, { height: `${to}px` }], {
      duration: 240,
      easing: EASE,
    });
    anim = currentAnim;
    const finish = () => {
      if (anim !== currentAnim) return;
      anim = undefined;
      tabs.style.overflow = '';
      height = tabs.offsetHeight;
    };
    currentAnim.finished.then(finish, finish);
  }).observe(list, { attributes: true, attributeFilter: ['aria-selected'], subtree: true });
}

function initStackBars() {
  const bars = Array.from(document.querySelectorAll<HTMLElement>('[data-rg-stack-bar]')).filter(
    (b) => !bound.has(b),
  );
  if (bars.length === 0) return;

  const updaters = new Map<HTMLElement, () => void>();
  const labelOf = (el: Element) => (el.textContent || '').trim();
  const groupsFor = (key: string) =>
    Array.from(document.querySelectorAll<TabsEl>(`starlight-tabs[data-sync-key="${CSS.escape(key)}"]`));

  const syncBarState = (key: string, value: string) => {
    for (const bar of bars) {
      if (bar.dataset.syncKey !== key) continue;
      const btns = Array.from(bar.querySelectorAll<HTMLButtonElement>('[data-stack-option]'));
      if (!btns.some((b) => b.dataset.stackOption === value)) continue;
      btns.forEach((b) => b.setAttribute('aria-pressed', String(b.dataset.stackOption === value)));
      updaters.get(bar)?.();
    }
  };

  const applyChoice = (bar: HTMLElement, key: string, value: string) => {
    let anchor: HTMLElement | null = null;
    let prevTop = 0;
    if (window.scrollY > 0) {
      const bottom = bar.getBoundingClientRect().bottom;
      for (const h of document.querySelectorAll<HTMLElement>('.sl-markdown-content :is(h2, h3)')) {
        const top = h.getBoundingClientRect().top;
        if (h.offsetParent !== null && top >= bottom - 8) {
          anchor = h;
          prevTop = top;
          break;
        }
      }
    }

    syncBarState(key, value);
    try {
      localStorage.setItem(`${STORAGE_PREFIX}${key}`, value);
    } catch {}
    for (const group of groupsFor(key)) {
      const tabs = Array.from(
        group.querySelector('[role="tablist"]')?.querySelectorAll<HTMLElement>('[role="tab"]') ?? [],
      );
      const idx = tabs.findIndex((t) => labelOf(t) === value);
      const tab = tabs[idx];
      if (!tab || tab.getAttribute('aria-selected') === 'true') continue;
      if (typeof group.switchTab === 'function') group.switchTab(tab, idx, false);
      else tab.click();
    }

    if (anchor && anchor.offsetParent !== null) {
      const delta = anchor.getBoundingClientRect().top - prevTop;
      if (Math.abs(delta) > 1) window.scrollBy(0, delta);
    }
  };

  const keys = new Set<string>();
  for (const bar of bars) {
    bound.add(bar);
    const key = bar.dataset.syncKey;
    const strip = bar.querySelector<HTMLElement>('.rg-tab-strip');
    if (!key || !strip) continue;
    keys.add(key);

    updaters.set(
      bar,
      trackUnderline(strip, () => strip.querySelector<HTMLElement>('[aria-pressed="true"]')),
    );

    strip.addEventListener('click', (e) => {
      const val = (e.target as Element | null)?.closest<HTMLElement>('[data-stack-option]')?.dataset.stackOption;
      if (val) applyChoice(bar, key, val);
    });

    strip.addEventListener('keydown', (e) => {
      const btns = Array.from(strip.querySelectorAll<HTMLButtonElement>('[data-stack-option]'));
      const i = btns.indexOf(document.activeElement as HTMLButtonElement);
      if (i === -1) return;
      const next =
        e.key === 'ArrowRight'
          ? (i + 1) % btns.length
          : e.key === 'ArrowLeft'
            ? (i - 1 + btns.length) % btns.length
            : e.key === 'Home'
              ? 0
              : e.key === 'End'
                ? btns.length - 1
                : -1;
      if (next === -1) return;
      e.preventDefault();
      btns[next].focus();
      if (btns[next].dataset.stackOption) applyChoice(bar, key, btns[next].dataset.stackOption);
    });
  }

  for (const key of keys) {
    for (const group of groupsFor(key)) {
      group.dataset.rgControlled = '1';
      const list = group.querySelector<HTMLElement>('[role="tablist"]');
      if (!list) continue;
      const reflect = () => {
        const sel = list.querySelector('[role="tab"][aria-selected="true"]');
        if (sel) syncBarState(key, labelOf(sel));
      };
      new MutationObserver(reflect).observe(list, {
        attributes: true,
        attributeFilter: ['aria-selected'],
        subtree: true,
      });
      reflect();
    }
  }
}

function initToc(nav: HTMLElement) {
  const place = () => {
    const active = nav.querySelector<HTMLElement>('a[aria-current="true"]');
    if (!active || active.offsetHeight === 0) return;
    nav.style.setProperty('--rg-toc-y', `${active.offsetTop}px`);
    nav.style.setProperty('--rg-toc-h', `${active.offsetHeight}px`);
    if (!nav.dataset.marker) {
      nav.dataset.marker = 'init';
      requestAnimationFrame(() =>
        requestAnimationFrame(() => {
          nav.dataset.marker = 'ready';
        }),
      );
    }
  };
  new MutationObserver(place).observe(nav, {
    attributes: true,
    attributeFilter: ['aria-current'],
    subtree: true,
  });
  new ResizeObserver(place).observe(nav);
  place();
}

function initDocsUi() {
  if (!('ResizeObserver' in window) || !('MutationObserver' in window)) return;
  document.querySelectorAll<HTMLElement>('starlight-tabs').forEach((el) => {
    if (!bound.has(el)) {
      bound.add(el);
      initTabs(el);
    }
  });
  initStackBars();
  document.querySelectorAll<HTMLElement>('.right-sidebar-panel starlight-toc nav').forEach((nav) => {
    if (!bound.has(nav)) {
      bound.add(nav);
      initToc(nav);
    }
  });
  syncTocVisibility();
}

document.addEventListener('astro:page-load', initDocsUi);
