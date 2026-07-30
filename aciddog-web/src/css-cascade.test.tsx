/* Catch a deleted *override* of a still-defined class (t-058e0d385c7d).
 *
 * WHAT A GREEN RUN DOES AND DOES NOT MEAN
 *
 *   1. COVERAGE IS THE FIXTURE LIST AND NOTHING ELSE. This is the headline
 *      limitation, and it is the one to read before quoting this suite. It
 *      witnesses the 22 elements in FIXTURES below. custom.css holds ~53
 *      override-shaped rules and the forge sheets another ~36; all but the 9
 *      named in TARGET_OVERRIDES are uncovered. A green run means "the
 *      witnessed elements still cascade as recorded" — it does NOT mean "CSS
 *      regressions are caught". scripts/css-orphan-check.mjs is blind to lost
 *      overrides (its own limitation 1) and this suite is blind to everything
 *      outside its fixtures; together they still do not add up to the claim.
 *   2. happy-dom IS NOT A BROWSER. No layout, and any selector its parser
 *      rejects is skipped — `leaves no selector unparseable` below pins that
 *      at zero so the hole cannot open quietly. The witness records DECLARED
 *      values (`var(--text-2)`, not the resolved colour).
 *   3. CASCADE LAYERS AND @supports ARE NOT MODELLED. No loaded sheet uses
 *      them today and `understands every at-rule the sheets use` fails the
 *      moment one does, rather than dropping the rules on the floor.
 *      `!important` and specificity ARE modelled (see `winner`).
 *   4. SHORTHANDS ARE RECORDED AS LONGHANDS. happy-dom's CSSOM expands
 *      `flex: 0 0 auto` at parse time, so the witness names `flex-grow` /
 *      `flex-shrink` / `flex-basis`, never `flex`. That is also the correct
 *      cascade unit — the cascade resolves per longhand, not per shorthand.
 *   5. A DECLARATION happy-dom's VALUE PARSER REJECTS IS DROPPED SILENTLY, and
 *      the rule then looks like it lost. `width: min(80vw, 280px)` is the live
 *      example: custom.css's drawer width never reaches the CSSOM, so the
 *      sidebar witness records forge's `var(--sidebar-w)` won by a selector
 *      whose text is identical (`.fsidebar @media (max-width: 1024px)`).
 *      A real browser gives 280px there. Read a surprising `by` as a possible
 *      parser hole before reading it as a lost override.
 *
 * WHY THIS SHAPE
 *
 * The regression that motivated the ticket is `.remote-machine-row .fbadge`,
 * deleted by ecc6575 while `.fbadge` kept its base definition in forge's
 * console.css. No token-level check can see that, and no *static* check can
 * see it either: `fbadge` is emitted by forge's <Badge> and never appears
 * literally in aciddog-web/src, so resolving component → class requires
 * RENDERING THE COMPONENT. Hence real components, not hand-written HTML — a
 * hand-written `class="fbadge fbadge-success"` would re-encode by hand the one
 * mapping this suite exists to check.
 *
 * The witness records the DECIDED set: every property ANY matching rule
 * declares, resolved to its winning value AND the selector that won it. Not
 * getComputedStyle wholesale (mostly initial values nobody declared, and it
 * churns on every unrelated edit); not the *contested* set (a property only
 * the override declares would never enter the witness, so its loss would stay
 * invisible).
 *
 * UPDATING THE WITNESS: `pnpm test -u`. That makes rubber-stamping a
 * regression easy, so two things guard it — the `by` field, which lets a
 * reviewer see that `.remote-machine-row .fbadge` stopped winning and
 * `.remote-machine-row span` took over, and `still lets every targeted
 * override win something`, which fails on a deleted override no matter how
 * many times anyone re-runs `-u`.
 */

import { readFileSync } from 'node:fs';

import { ChatComposer, ChatView } from '@forge/chat';
import type { ChatItem, ChatParticipant } from '@forge/chat';
import { Badge } from '@forge/ui';
import { render } from 'solid-js/web';
import type { JSX } from 'solid-js';
import { afterEach, describe, expect, it } from 'vitest';

import { loadedSheets } from '../scripts/loaded-sheets.mjs';

/* ---------------- the loaded cascade ---------------------------------------
 * Read from disk, never `?raw`: vitest stubs CSS, so an in-repo
 * `./forge/custom.css?raw` imports as '' — silently, producing an empty
 * cascade and a witness of nothing — and Vite denies the sibling forge path
 * outright ("Denied ID …/forge/packages/ui/styles/console.css?raw") because it
 * is outside `server.fs`. The sheet LIST comes from scripts/loaded-sheets.mjs,
 * the same resolution scripts/css-orphan-check.mjs uses, so the two gates
 * cannot disagree about what the app loads. */

const SHEETS = loadedSheets(process.cwd());

for (const sheet of SHEETS) {
  const style = document.createElement('style');
  style.textContent = readFileSync(sheet.file, 'utf8');
  document.head.appendChild(style);
}

interface Rule {
  selector: string;
  /** The enclosing @media condition, or null at the top level. */
  media: string | null;
  /** Document order across all sheets — the cascade's last tiebreak. */
  order: number;
  specificity: [number, number, number];
  properties: string[];
  style: CSSStyleDeclaration;
}

/** At-rules no element can ever match, so skipping them loses nothing. */
const INERT_AT_RULES = ['CSSFontFaceRule', 'CSSKeyframesRule'];

const rules: Rule[] = [];
/** At-rule kinds this walker does not model — asserted empty below. */
const unmodelledAtRules = new Set<string>();

function collect(list: CSSRuleList, media: string | null): void {
  for (const rule of list) {
    if (rule instanceof CSSMediaRule) {
      const condition = rule.conditionText || rule.media.mediaText;
      collect(rule.cssRules, media === null ? condition : `${media} and ${condition}`);
    } else if (rule instanceof CSSStyleRule) {
      // One CSSStyleRule carries the whole `a, b` list; the witness needs the
      // individual selector that won, so the list is split back apart here.
      for (const selector of splitSelectorList(rule.selectorText)) {
        const properties: string[] = [];
        for (let i = 0; i < rule.style.length; i++) properties.push(rule.style.item(i));
        if (properties.length === 0) continue;
        rules.push({
          selector,
          media,
          order: rules.length,
          specificity: specificity(selector),
          properties,
          style: rule.style,
        });
      }
    } else if (!INERT_AT_RULES.includes(rule.constructor.name)) {
      unmodelledAtRules.add(rule.constructor.name);
    }
  }
}

/* ---------------- selector arithmetic -------------------------------------- */

/** Index just past the identifier starting at `i` (escapes included). */
function endOfIdent(s: string, i: number): number {
  let j = i;
  while (j < s.length) {
    if (s[j] === '\\') j += 2;
    else if (/[\w-]/.test(s[j])) j++;
    else break;
  }
  return j;
}

/** Index just past the `open`…`close` group starting at `i`, nesting aware. */
function endOfGroup(s: string, i: number, open: string, close: string): number {
  let depth = 0;
  let j = i;
  let quote = '';
  for (; j < s.length; j++) {
    const c = s[j];
    if (quote) {
      if (c === '\\') j++;
      else if (c === quote) quote = '';
    } else if (c === '"' || c === "'") quote = c;
    else if (c === open) depth++;
    else if (c === close && --depth === 0) return j + 1;
  }
  return j;
}

/** Split `a, b:is(c, d)` into its top-level selectors. */
function splitSelectorList(list: string): string[] {
  const out: string[] = [];
  let start = 0;
  let quote = '';
  let depth = 0;
  for (let i = 0; i < list.length; i++) {
    const c = list[i];
    if (quote) {
      if (c === '\\') i++;
      else if (c === quote) quote = '';
    } else if (c === '"' || c === "'") quote = c;
    else if (c === '(' || c === '[') depth++;
    else if (c === ')' || c === ']') depth--;
    else if (c === ',' && depth === 0) {
      out.push(list.slice(start, i).trim());
      start = i + 1;
    }
  }
  out.push(list.slice(start).trim());
  return out.filter((s) => s.length > 0);
}

/** Pseudo-elements CSS2 spelled with one colon — they count as elements. */
const LEGACY_PSEUDO_ELEMENTS = new Set(['before', 'after', 'first-line', 'first-letter']);
/** Their argument list carries the specificity, not the pseudo-class itself. */
const TRANSPARENT_PSEUDO_CLASSES = new Set(['is', 'not', 'has']);

/** [ids, classes/attributes/pseudo-classes, elements/pseudo-elements]. */
function specificity(selector: string): [number, number, number] {
  let ids = 0;
  let classes = 0;
  let elements = 0;
  let i = 0;
  while (i < selector.length) {
    const c = selector[i];
    if (c === '#') {
      ids++;
      i = endOfIdent(selector, i + 1);
    } else if (c === '.') {
      classes++;
      i = endOfIdent(selector, i + 1);
    } else if (c === '[') {
      classes++;
      i = endOfGroup(selector, i, '[', ']');
    } else if (c === ':') {
      const doubled = selector[i + 1] === ':';
      const nameEnd = endOfIdent(selector, i + (doubled ? 2 : 1));
      const name = selector.slice(i + (doubled ? 2 : 1), nameEnd).toLowerCase();
      if (selector[nameEnd] === '(') {
        const end = endOfGroup(selector, nameEnd, '(', ')');
        if (name === 'where') {
          // :where() contributes nothing, by definition.
        } else if (TRANSPARENT_PSEUDO_CLASSES.has(name)) {
          const inner = splitSelectorList(selector.slice(nameEnd + 1, end - 1)).map(specificity);
          const most = inner.reduce<[number, number, number]>(
            (best, s) => (compareSpecificity(s, best) > 0 ? s : best),
            [0, 0, 0],
          );
          ids += most[0];
          classes += most[1];
          elements += most[2];
        } else {
          classes++;
        }
        i = end;
      } else {
        if (doubled || LEGACY_PSEUDO_ELEMENTS.has(name)) elements++;
        else classes++;
        i = nameEnd;
      }
    } else if (c === '*' || c === '>' || c === '+' || c === '~' || /\s/.test(c) || c === '|') {
      i++;
    } else {
      const end = endOfIdent(selector, i);
      if (end > i) elements++;
      i = Math.max(end, i + 1);
    }
  }
  return [ids, classes, elements];
}

function compareSpecificity(a: [number, number, number], b: [number, number, number]): number {
  return a[0] - b[0] || a[1] - b[1] || a[2] - b[2];
}

// Walked here, not at the declaration above, because `collect` reaches forward
// into the selector arithmetic and a module-scope call would run first.
for (const sheet of document.styleSheets) collect(sheet.cssRules, null);

/* ---------------- the witness ---------------------------------------------- */

interface Decision {
  value: string;
  by: string;
}

/** `matchMedia` is stable for a viewport, so evaluate each condition once. */
function mediaOracle(): (condition: string) => boolean {
  const cache = new Map<string, boolean>();
  return (condition) => {
    let hit = cache.get(condition);
    if (hit === undefined) {
      hit = window.matchMedia(condition).matches;
      cache.set(condition, hit);
    }
    return hit;
  };
}

/** Selectors happy-dom's parser rejected — a silent coverage hole if non-zero. */
const unparseableSelectors = new Set<string>();

function matches(element: Element, selector: string): boolean {
  try {
    return element.matches(selector);
  } catch {
    unparseableSelectors.add(selector);
    return false;
  }
}

/**
 * The cascade winner for `property` among `candidates`, in the real order:
 * `!important` first, then specificity, then document order.
 */
function winner(candidates: Rule[], property: string): Rule {
  let best = candidates[0];
  const important = (r: Rule) => (r.style.getPropertyPriority(property) === 'important' ? 1 : 0);
  for (const rule of candidates.slice(1)) {
    const byWeight =
      important(rule) - important(best) ||
      compareSpecificity(rule.specificity, best.specificity) ||
      rule.order - best.order;
    if (byWeight > 0) best = rule;
  }
  return best;
}

/**
 * Every property some matching rule declares, with the value and selector that
 * won it. Media conditions are evaluated against the CURRENT viewport, so the
 * same element yields a different witness at each width — which is the point:
 * 6 of the 9 targeted overrides live inside a `@media` block (5 at 768px, one
 * at 1024px) and a desktop-only witness would cover exactly none of them.
 */
function decidedProperties(
  element: Element,
  media: (c: string) => boolean,
): Record<string, Decision> {
  const candidates = rules.filter(
    (r) => (r.media === null || media(r.media)) && matches(element, r.selector),
  );
  const properties = new Set<string>();
  for (const rule of candidates) for (const property of rule.properties) properties.add(property);

  const decided: Record<string, Decision> = {};
  for (const property of [...properties].sort()) {
    const declaring = candidates.filter((r) => r.properties.includes(property));
    const won = winner(declaring, property);
    decided[property] = {
      value: won.style.getPropertyValue(property),
      by: won.media === null ? won.selector : `${won.selector} @media ${won.media}`,
    };
  }
  return decided;
}

/* ---------------- fixtures --------------------------------------------------
 * Small hand-authored snippets pairing the app's container class with the REAL
 * forge component, NOT a full panel render: RemoteControlPanel and AgentChat
 * need the store and the API client mocked, and that cost buys nothing here
 * because the cascade depends only on the class attributes the component
 * emits. Elements this file authors itself carry `data-witness`; elements a
 * component emits are addressed by their own class. */

const PARTICIPANTS: ChatParticipant[] = [
  { id: 'agent', name: 'claude' },
  { id: 'user', name: 'you' },
];

const CHAT_ITEMS: ChatItem[] = [
  {
    id: 'm1',
    author: 'agent',
    at: '2026-01-02T03:04:05.000Z',
    blocks: [
      { kind: 'text', text: 'Reading the entry module.' },
      {
        kind: 'tool',
        tool: {
          name: 'read_file',
          status: 'success',
          defaultOpen: true,
          args: '{"path":"src/index.tsx"}',
          result: 'ok',
        },
      },
    ],
  },
];

interface Fixture {
  name: string;
  widths: number[];
  mount: () => JSX.Element;
  /** label → selector, resolved inside the mounted host. */
  witnesses: Record<string, string>;
}

const DESKTOP = 1400;
/**
 * Inside the compact band: below `COMPACT_QUERY` (1024px, `useIsCompact`) and
 * above `MOBILE_QUERY` (768px). That band is where t-c5a6a6a215f9 lived — the
 * sidebar was already off-canvas by forge's own 1024px rule while every
 * aciddog rule that opens it, and the hamburger that summons it, still waited
 * for 768. Witnessing only DESKTOP and MOBILE puts one width on each side of a
 * 256px hole and sees none of it.
 */
const COMPACT = 900;
/** Below the repo's 768px breakpoint (`useIsMobile`, src/state/mobile.ts). */
const MOBILE = 500;
/**
 * The compact tier's own edge — forge's `console.css:811`, mirrored by
 * `COMPACT_QUERY`. Used as the PAIR `COMPACT_MAX + 1` / `COMPACT_MAX`, because
 * a boundary is only witnessed by the value flipping across it; either width
 * alone records a value with nothing to compare it to.
 */
const COMPACT_MAX = 1024;
/**
 * The medium tier's edge (t-39aca3f1ff06): at 1201 the topbar keeps the tunnel
 * host text and the usage pill's digits, at 1200 it sheds both. Witnessed as a
 * pair because the assertion is the flip, and happy-dom evaluates the boundary
 * correctly — at width N `(max-width: N)` matches and `(max-width: N-1)` does
 * not. What the flip buys is measured in a browser, not here: happy-dom has no
 * layout, so nothing in this file can see the 150px of document h-scroll the
 * rule removes at 1025px.
 */
const MEDIUM_ABOVE = 1201;
const MEDIUM = 1200;

const FIXTURES: Fixture[] = [
  {
    name: 'remote machine row',
    widths: [DESKTOP, MOBILE],
    mount: () => (
      <div class="remote-machine-row">
        <Badge tone="success" dot>
          online
        </Badge>
        <strong>machine-1</strong>
        <span data-witness="info">never connected</span>
      </div>
    ),
    witnesses: {
      'status badge': 'span.fbadge',
      'info span': '[data-witness="info"]',
    },
  },
  {
    name: 'topbar notification bell',
    widths: [DESKTOP, MOBILE],
    // NotificationBell.tsx writes `.ftopbar-icon-btn` literally rather than
    // using forge's <IconButton>, and toggles `is-active` with classList; the
    // fixture mirrors that, holding both states at once so the base override
    // and the `.is-active` one are each witnessed on their own element.
    //
    // The bell is mounted inside the real topbar header (App.tsx:262), not on
    // its own, because the header is what decides whether the open dropdown is
    // visible at all: `.ftopbar` is sticky with a z-index, so it opens a
    // stacking context and its OWN z-index — not `.notif-panel`'s 70 — is what
    // competes with `.task-detail` (t-3218e9738f8f). The `.app-topbar` and
    // `.notif-panel` witnesses pin both halves of that comparison; the
    // `.task-detail` fixture below pins the other side of it. happy-dom has no
    // paint order, so this records the numbers, not the resolved stacking —
    // a green run is not evidence the dropdown is on top.
    mount: () => (
      <header class="ftopbar app-topbar">
        <div class="notif-bell">
          <button class="ftopbar-icon-btn" data-witness="idle" title="Notifications">
            bell
          </button>
          <button class="ftopbar-icon-btn is-active" data-witness="open" title="Notifications">
            bell
          </button>
          <span class="notif-count">3</span>
          <div class="notif-panel">
            <div class="notif-head">
              <span class="eyebrow">Notifications</span>
            </div>
            <div class="notif-empty">Nothing needs your attention.</div>
          </div>
        </div>
      </header>
    ),
    witnesses: {
      topbar: 'header.app-topbar',
      'bell button': '[data-witness="idle"]',
      'bell button, panel open': '[data-witness="open"]',
      'unread count': 'span.notif-count',
      'dropdown panel': 'div.notif-panel',
    },
  },
  {
    // The breadcrumb trail, witnessed ACROSS its breakpoint rather than at the
    // three per-tier widths: the assertion is the value FLIP between 1025 and
    // 1024, where forge's `.ftopbar-crumbs { display: flex }` stops winning and
    // aciddog's compact-tier `.app-crumbs { display: none }` takes over. 1024 is
    // the compact boundary forge sets for the sidebar (console.css:811) and the
    // width where this rule used to disagree with it by one pixel
    // (t-e4951133548b). DESKTOP/COMPACT/MOBILE cannot see that: 1400 is above
    // both candidate rules and 900 and 500 are below both, so all three record
    // the same value whether the rule says 1023 or 1024. Only the pair does.
    //
    // `by` is meaningful here because the two rules name DIFFERENT classes
    // (forge's `.ftopbar-crumbs`, aciddog's `.app-crumbs`), unlike the
    // `.ftopbar-hamburger` case where a base rule and a media rule share one
    // selector text and `by` cannot tell them apart. Mounted inside the real
    // header because `.ftopbar-crumbs` is a child rule.
    name: 'topbar breadcrumb trail',
    widths: [COMPACT_MAX + 1, COMPACT_MAX],
    mount: () => (
      <header class="ftopbar app-topbar">
        <div class="ftopbar-crumbs app-crumbs">
          <span>aciddog</span>
          <span class="sep">/</span>
          <span class="crumb-name">a-workspace-with-a-long-name</span>
          <span class="sep">/</span>
          <span class="crumb-name" data-witness="tail">
            a-tab-with-a-long-name
          </span>
        </div>
      </header>
    ),
    witnesses: {
      'crumb trail': 'div.app-crumbs',
      'crumb name': '[data-witness="tail"]',
    },
  },
  {
    // The drawer the dropdown has to paint over. Hand-authored rather than
    // mounted from TaskDetail.tsx, which needs the taskman store and the API
    // client; the cascade depends only on the class, and this is aciddog's own
    // markup, so there is no component → class mapping to discover here.
    name: 'task properties panel',
    widths: [DESKTOP, MOBILE],
    mount: () => (
      <div class="task-detail">
        <div class="task-detail-body">worklog</div>
      </div>
    ),
    witnesses: {
      'detail drawer': 'div.task-detail',
    },
  },
  {
    // The two-tier drawer (t-c5a6a6a215f9). Hand-authored: forge ships no
    // app-shell component, and App.tsx writes all three classes literally.
    //
    // What the snapshot has to show is a VALUE FLIP ACROSS WIDTHS, not a
    // selector: `.ftopbar-hamburger`'s base rule and the rule that reveals it
    // share the same selector text, so both record as the bare
    // `.ftopbar-hamburger` and TARGET_OVERRIDES membership would prove nothing
    // about it. `display` is `none` at 1400 and `inline-flex` at 900 and 500,
    // and `transform` on the open sidebar is `translateX(0)` won by
    // `.fsidebar.is-open @media (max-width: 1024px)` at both of those widths.
    // Collapsing the drawer rules back to 768px puts the 900px witness back on
    // forge's `translateX(-100%)` with a `display: none` hamburger, which is
    // exactly the defect.
    //
    // The sidebar carries `is-open` because the closed state is the one that
    // is identical either side of the bug: only the open one distinguishes
    // "the drawer opens here" from "the drawer is off-canvas for ever".
    //
    // Its `width` is the header's limitation 5 in the flesh: happy-dom drops
    // `min(80vw, 280px)`, so the snapshot records forge's 240px
    // `var(--sidebar-w)` under a selector spelt exactly like aciddog's. The
    // drawer really is 280px wide in a browser.
    name: 'app shell drawer',
    widths: [DESKTOP, COMPACT, MOBILE],
    mount: () => (
      <div class="app-shell">
        <header class="ftopbar app-topbar">
          <button class="ftopbar-icon-btn ftopbar-hamburger" title="Menu">
            menu
          </button>
        </header>
        <nav class="fsidebar is-open">
          <div class="fsidebar-footer">actions</div>
        </nav>
      </div>
    ),
    witnesses: {
      shell: 'div.app-shell',
      hamburger: 'button.ftopbar-hamburger',
      'sidebar, open': 'nav.fsidebar',
      'drawer footer': 'div.fsidebar-footer',
    },
  },
  {
    // The medium tier's two shed labels (t-39aca3f1ff06). Hand-authored: the
    // tunnel link is written literally in App.tsx and UsagePill.tsx's markup is
    // aciddog's own too, while mounting the real pill would start its polling
    // interval and need the subman store faked — there is no component → class
    // mapping to discover here, unlike the forge-emitted fixtures above.
    //
    // The pill carries `is-danger` because the near-cap tone is the half of
    // this fix that is easy to lose: hiding .usage-pill-seg hides the only
    // colour signal an account is nearly capped, so the tone moves onto the
    // pill (and with the digits gone, onto the Gauge icon) inside the band.
    // The snapshot therefore has to show BOTH flips at 1200 — the two labels
    // going `display: none`, and the pill's `color` becoming var(--danger-fg)
    // rather than staying the inherited .conn-status grey.
    name: 'topbar medium-tier labels',
    widths: [MEDIUM_ABOVE, MEDIUM],
    mount: () => (
      <header class="ftopbar app-topbar">
        <a
          class="conn-status tunnel-link"
          href="https://example.trycloudflare.com"
          title="Public URL"
        >
          <span class="tunnel-host">worried-turtle-drives-slowly.trycloudflare.com</span>
        </a>
        <button class="conn-status usage-pill is-danger" title="claude/work: 5h 94% used">
          <span class="usage-pill-seg col-mono is-danger">claude 94%</span>
        </button>
      </header>
    ),
    witnesses: {
      'tunnel host': 'span.tunnel-host',
      'usage pill, near cap': 'button.usage-pill',
      'usage segment': 'span.usage-pill-seg',
    },
  },
  {
    name: 'agent chat',
    widths: [DESKTOP, MOBILE],
    mount: () => (
      <div class="agent-chat">
        <ChatView
          class="agent-chat-view"
          items={CHAT_ITEMS}
          participants={PARTICIPANTS}
          self="user"
          variant="room"
        />
        {/* A non-empty draft: an empty one disables the send button, and
            `:disabled` is a different set of matching rules. */}
        <ChatComposer value="ship it" onChange={() => {}} onSend={() => {}} />
      </div>
    ),
    witnesses: {
      'message group': '.fchat-group',
      'message group gutter': '.fchat-group-gutter',
      'tool call body': '.fchat-tool-body',
      'composer send button': '.fchat-composer-send',
      'composer textarea': '.fchat-composer textarea',
    },
  },
];

/**
 * The override-shaped rules this suite exists to hold — every custom.css rule
 * whose last compound names a class emitted by a forge component rather than
 * by aciddog-web's own markup, plus the one element-tail rule in that block.
 * That population is not arbitrary: BOTH regressions on record live in it
 * (`.remote-machine-row .fbadge`, this ticket, and `.notif-bell
 * .ftopbar-icon-btn`, t-c03e7c14cf25 — the one that went eight days
 * unnoticed). `.fsidebar.is-open` is the third: forge's own sheet declares
 * `transform: translateX(-100%)` on `.fsidebar` at <=1024px, so deleting
 * aciddog's rule leaves the drawer defined, off-canvas and unopenable
 * (t-c5a6a6a215f9).
 *
 * Asserted separately from the snapshot on purpose. A snapshot only fails
 * until somebody runs `-u`; this fails until the rule comes back.
 *
 * It is NOT a general guard, and `.ftopbar-hamburger` is the counter-example:
 * its base rule and its reveal rule share the same selector text, so both
 * record as `.ftopbar-hamburger` and membership here would hold even with the
 * reveal gone. Only the value flip across widths in the snapshot pins that.
 */
const TARGET_OVERRIDES = [
  '.fsidebar.is-open',
  '.notif-bell .ftopbar-icon-btn',
  '.notif-bell .ftopbar-icon-btn.is-active',
  '.remote-machine-row .fbadge',
  '.agent-chat .fchat-composer textarea',
  '.agent-chat .fchat-composer-send',
  '.agent-chat .fchat-tool-body',
  '.agent-chat .fchat-group',
  '.agent-chat .fchat-group-gutter',
];

/* ---------------- the suite ------------------------------------------------- */

interface Viewport {
  setViewport(size: { width: number; height: number }): void;
}

function setWidth(width: number): void {
  (window as unknown as { happyDOM: Viewport }).happyDOM.setViewport({ width, height: 900 });
}

const mounted: (() => void)[] = [];

afterEach(() => {
  // Emptying document.body would orphan the roots, not dispose them, and one
  // test mounts every fixture — so each render's own disposer is kept.
  while (mounted.length > 0) mounted.pop()!();
  document.body.replaceChildren();
});

/** Mount `fixture` at `width` and witness each of its elements. */
function witness(fixture: Fixture, width: number): Record<string, Record<string, Decision>> {
  setWidth(width);
  const host = document.createElement('div');
  document.body.append(host);
  mounted.push(render(fixture.mount, host));

  const media = mediaOracle();
  const out: Record<string, Record<string, Decision>> = {};
  for (const [label, selector] of Object.entries(fixture.witnesses)) {
    const found = host.querySelectorAll(selector);
    // A fixture that stopped rendering its own subject would otherwise
    // snapshot as an empty object and pass for ever.
    expect(found.length, `${fixture.name} / ${label}: "${selector}" matched ${found.length}`).toBe(
      1,
    );
    out[label] = decidedProperties(found[0], media);
  }
  return out;
}

describe('the loaded cascade is what it was', () => {
  it('reads every sheet index.tsx imports', () => {
    expect(SHEETS.map((s) => s.spec)).toMatchSnapshot();
    expect(rules.length).toBeGreaterThan(1000);
  });

  it('understands every at-rule the sheets use', () => {
    // A sheet growing an @supports or @layer block would otherwise have its
    // rules dropped on the floor, quietly shrinking the witness.
    expect([...unmodelledAtRules]).toEqual([]);
  });

  for (const fixture of FIXTURES)
    for (const width of fixture.widths)
      it(`witnesses ${fixture.name} at ${width}px`, () => {
        expect(witness(fixture, width)).toMatchSnapshot();
      });

  /**
   * Asserted outside the snapshot on purpose, the same reasoning as
   * `still lets every targeted override win something`: a snapshot only fails
   * until somebody runs `-u`, and reverting the medium tier has to stay a
   * failure until the rule comes back. TARGET_OVERRIDES cannot carry these —
   * it is forge-emitted classes only, and both of these are aciddog's own.
   */
  it('sheds the topbar informational labels at the medium tier edge', () => {
    const fixture = FIXTURES.find((f) => f.name === 'topbar medium-tier labels')!;
    const above = witness(fixture, MEDIUM_ABOVE);
    const inside = witness(fixture, MEDIUM);

    // At 1201 nothing declares `display` for either label, so the property is
    // absent from the witness entirely — which is itself the flip's other half.
    expect(above['tunnel host'].display?.value).toBeUndefined();
    expect(above['usage segment'].display?.value).toBeUndefined();
    expect(inside['tunnel host'].display.value).toBe('none');
    expect(inside['usage segment'].display.value).toBe('none');

    // §6.2 of the spec: the near-cap tone has to survive the collapse on the
    // pill (hence the Gauge icon), and must not leak above the band, where the
    // visible segments tint themselves and the pill must stay neutral.
    expect(above['usage pill, near cap'].color.value).toBe('var(--fg-2)');
    expect(inside['usage pill, near cap'].color.value).toBe('var(--danger-fg)');
  });

  it('leaves no selector unparseable', () => {
    // Populated by the witness runs above; vitest runs a file's tests in
    // declaration order, so by here every fixture has been through `matches`.
    expect([...unparseableSelectors]).toEqual([]);
  });

  it('still lets every targeted override win something', () => {
    const winners = new Set<string>();
    for (const fixture of FIXTURES)
      for (const width of fixture.widths)
        for (const element of Object.values(witness(fixture, width)))
          for (const decision of Object.values(element))
            winners.add(decision.by.replace(/ @media .*$/, ''));

    expect(TARGET_OVERRIDES.filter((selector) => !winners.has(selector))).toEqual([]);
  });
});
