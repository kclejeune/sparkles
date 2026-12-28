#!/usr/bin/env node
// Static design-system linter for Sparkles UI (Phase 1 guardrails).
//
// Uses Svelte's compiler parser to inspect templates, scoped CSS, scripts and
// keymap.ts against a committed shrink-only baseline (design-lint-baseline.json).
// Any new violation (count above baseline for a file and rule) exits 1.
//
// Usage:
//   node scripts/design-lint.mjs                        # strict check against baseline (+ auto git-base shrink check; skips base comparison if base ref has no baseline yet)
//   node scripts/design-lint.mjs --check-shrink[=ref]   # require git ref (default DESIGN_LINT_BASE or origin/main) to resolve and contain a baseline, failing if baseline grew
//   node scripts/design-lint.mjs --base=<ref>           # override git ref for shrink comparison (requires ref to resolve and contain a baseline)
//   node scripts/design-lint.mjs --update-baseline      # tighten baseline (shrink-only)
//   node scripts/design-lint.mjs --init-baseline        # create initial baseline (requires --force if present)
//   node scripts/design-lint.mjs --json                 # print violations as JSON

import { execFileSync } from 'node:child_process';
import { existsSync, readdirSync, readFileSync, statSync, writeFileSync } from 'node:fs';
import { dirname, join, relative, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { parse } from 'svelte/compiler';

const __dirname = dirname(fileURLToPath(import.meta.url));
export const UI_ROOT = resolve(__dirname, '..');
export const DEFAULT_BASELINE_PATH = join(__dirname, 'design-lint-baseline.json');

export const KNOWN_BREAKPOINTS = new Set([760, 761, 1199, 1200]);

const SPACING_PROPS = new Set([
  'padding',
  'padding-top',
  'padding-right',
  'padding-bottom',
  'padding-left',
  'padding-inline',
  'padding-inline-start',
  'padding-inline-end',
  'padding-block',
  'padding-block-start',
  'padding-block-end',
  'margin',
  'margin-top',
  'margin-right',
  'margin-bottom',
  'margin-left',
  'margin-inline',
  'margin-inline-start',
  'margin-inline-end',
  'margin-block',
  'margin-block-start',
  'margin-block-end',
  'gap',
  'row-gap',
  'column-gap',
]);

const GLOBAL_KEYMAP_SCOPES = new Set([
  'global',
  'nav',
  'search',
  'dataset',
  'saved',
  'ask',
  'lens',
  'validation',
]);

const SHORTCUT_EXEMPT_FILES = new Set([
  'src/lib/keymap.ts',
  'src/lib/launcher.svelte.ts',
  'src/lib/palette.svelte.ts',
  'src/lib/components/ScopeSearch.svelte',
]);

const PLATFORM_HINT_EXEMPT_FILES = new Set(['src/lib/components/ScopeSearch.svelte']);

const PLATFORM_HINT_TEXT_RE = /(?:\bCtrl\s*(?:\+|↵|or\s+Alt)\b|\bCmd\s*\+|⌘|⌥)/;
const PLATFORM_HINT_EXPR_RE = /['"`][^'"`]*(?:⌘|⌥|Ctrl\s*(?:\+|↵|or\s+Alt)|Cmd\+)[^'"`]*['"`]/;

const NONZERO_PX_RE = /(?:^|[\s,(])-?(?:[1-9]\d*(?:\.\d+)?|0?\.[1-9]\d*)px\b/i;
const FONT_SIZE_LITERAL_RE = /\d+(?:\.\d+)?(?:px|rem|em|pt)\b/i;
const RADIUS_LITERAL_RE = /(?:^|[\s,])(?:[1-9]\d*(?:\.\d+)?|0?\.[1-9]\d*)(?:px|rem|em|%)\b/i;

/** @param {string} rel */
function isPrimitiveFile(rel) {
  return rel.startsWith('src/lib/ui/') || rel.startsWith('src/lib/components/ui/');
}

/** @param {string} source @param {number} offset */
function lineAt(source, offset) {
  let line = 1;
  const end = Math.min(Math.max(offset ?? 0, 0), source.length);
  for (let i = 0; i < end; i++) {
    if (source.charCodeAt(i) === 10) line++;
  }
  return line;
}

/** @param {unknown} node @param {(n: Record<string, any>) => void} visit */
function walkAst(node, visit) {
  if (!node || typeof node !== 'object') return;
  if (Array.isArray(node)) {
    for (const item of node) walkAst(item, visit);
    return;
  }
  const obj = /** @type {Record<string, any>} */ (node);
  if (typeof obj.type === 'string') visit(obj);
  for (const [k, v] of Object.entries(obj)) {
    if (k === 'parent' || k === 'loc' || k === 'name_loc') continue;
    if (v && typeof v === 'object') walkAst(v, visit);
  }
}

/** @param {any} attr */
function staticAttrText(attr) {
  if (!attr) return null;
  if (attr.value === true) return '';
  if (!Array.isArray(attr.value)) return null;
  if (attr.value.length === 0) return '';
  if (!attr.value.every((chunk) => chunk.type === 'Text')) return null;
  return attr.value.map((chunk) => chunk.data ?? chunk.raw ?? '').join('');
}

/** @param {any} attr */
function attrTextParts(attr) {
  if (!attr || !Array.isArray(attr.value)) return [];
  return attr.value
    .filter((chunk) => chunk.type === 'Text')
    .map((chunk) => ({ text: chunk.data ?? chunk.raw ?? '', start: chunk.start ?? attr.start }));
}

/** @param {any} attr */
function attrExpressionTags(attr) {
  if (!attr || !attr.value || attr.value === true) return [];
  if (Array.isArray(attr.value)) {
    return attr.value.filter((chunk) => chunk.type === 'ExpressionTag' && chunk.expression);
  }
  if (attr.value.type === 'ExpressionTag' && attr.value.expression) {
    return [attr.value];
  }
  return [];
}

/** @param {any} el */
function elementHasClass(el, className) {
  const re = new RegExp(`(?:^|\\s)${className}(?:\\s|$)`);
  for (const attr of el.attributes ?? []) {
    if (attr.type === 'ClassDirective' && attr.name === className) return true;
    if (attr.type === 'Attribute' && attr.name === 'class') {
      for (const part of attrTextParts(attr)) {
        if (re.test(part.text)) return true;
      }
      for (const chunk of attrExpressionTags(attr)) {
        let found = false;
        walkAst(chunk.expression, (n) => {
          if (n.type === 'Literal' && typeof n.value === 'string' && re.test(n.value)) {
            found = true;
          }
          if (
            n.type === 'TemplateElement' &&
            typeof n.value?.raw === 'string' &&
            re.test(n.value.raw)
          ) {
            found = true;
          }
        });
        if (found) return true;
      }
    }
  }
  return false;
}

const PRIMARY_WORD_RE = /(?:^|\s)primary(?:\s|$)/;

/** @param {any} node */
function exprAlwaysHasPrimary(node) {
  if (!node || typeof node !== 'object') return false;
  if (node.type === 'Literal' && typeof node.value === 'string') {
    return PRIMARY_WORD_RE.test(node.value);
  }
  if (node.type === 'TemplateLiteral') {
    return (node.quasis ?? []).some(
      (q) => typeof q.value?.raw === 'string' && PRIMARY_WORD_RE.test(q.value.raw),
    );
  }
  if (node.type === 'BinaryExpression' && node.operator === '+') {
    return exprAlwaysHasPrimary(node.left) || exprAlwaysHasPrimary(node.right);
  }
  return false;
}

/** @param {any} node */
function exprMentionsPrimary(node) {
  let found = false;
  walkAst(node, (n) => {
    if (n.type === 'Literal' && typeof n.value === 'string' && PRIMARY_WORD_RE.test(n.value)) {
      found = true;
    }
    if (
      n.type === 'TemplateElement' &&
      typeof n.value?.raw === 'string' &&
      PRIMARY_WORD_RE.test(n.value.raw)
    ) {
      found = true;
    }
  });
  return found;
}

/** Whether a dynamic `class` expression conditionally toggles the `primary` class. */
/** @param {any} expr */
function hasConditionalPrimaryClass(expr) {
  let found = false;
  walkAst(expr, (n) => {
    if (found) return;
    if (n.type === 'ConditionalExpression') {
      const cHas = exprMentionsPrimary(n.consequent);
      const aHas = exprMentionsPrimary(n.alternate);
      const cAlways = exprAlwaysHasPrimary(n.consequent);
      const aAlways = exprAlwaysHasPrimary(n.alternate);
      if ((cHas && !aAlways) || (aHas && !cAlways)) {
        found = true;
      }
    } else if (n.type === 'LogicalExpression') {
      if (exprMentionsPrimary(n.right)) found = true;
    } else if (n.type === 'Property') {
      const keyName =
        n.key?.type === 'Identifier' && !n.computed
          ? n.key.name
          : n.key?.type === 'Literal' && typeof n.key.value === 'string'
            ? n.key.value
            : null;
      if (
        keyName &&
        PRIMARY_WORD_RE.test(keyName) &&
        !(n.value?.type === 'Literal' && n.value.value === true)
      ) {
        found = true;
      }
    }
  });
  return found;
}

/**
 * Strip JS/TS comments while preserving string literals, newlines, and character offsets.
 * @param {string} code
 */
function stripJsComments(code) {
  return code.replace(
    /('(?:\\[\s\S]|[^'\\\n])*'|"(?:\\[\s\S]|[^"\\\n])*"|`(?:\\[\s\S]|[^`\\])*`)|(\/\/[^\n]*|\/\*[\s\S]*?\*\/)/g,
    (m, str) => (str ? m : m.replace(/[^\n]/g, ' ')),
  );
}

/**
 * Scan a JS/TS script block, standalone TS file, or inline template key handler for
 * unregistered shortcut listeners (including multiline chords).
 * @param {string} rel
 * @param {string} code
 * @param {number} baseOffset
 * @param {string} fullSource
 * @param {{ isKeyHandler?: boolean }} [opts]
 */
function scanScriptShortcuts(rel, code, baseOffset, fullSource, opts = {}) {
  /** @type {{ file: string, line: number, rule: string, message: string }[]} */
  const out = [];
  if (SHORTCUT_EXEMPT_FILES.has(rel) || isPrimitiveFile(rel)) return out;

  const cleaned = stripJsComments(code);
  const modKeyRe =
    /(?:\b(?:ctrlKey|metaKey|altKey)\b[^;{}]{0,240}?\b(?:key|code)(?:\.toLowerCase\(\)|\.toUpperCase\(\))?\s*===|\b(?:key|code)(?:\.toLowerCase\(\)|\.toUpperCase\(\))?\s*===\s*['"](?:[A-Za-z0-9]|Key[A-Z]|Digit\d|Enter|Escape|Space)['"][^;{}]{0,240}?\b(?:ctrlKey|metaKey|altKey)\b)/g;
  const singleLetterKeyRe = opts.isKeyHandler
    ? /\b[A-Za-z_$][\w$]*\.(?:key(?:\.toLowerCase\(\)|\.toUpperCase\(\))?\s*===\s*['"][a-zA-Z]['"]|code\s*===\s*['"]Key[A-Z]['"])/g
    : /\b(?:e|ev|evt|event)\.key(?:\.toLowerCase\(\)|\.toUpperCase\(\))?\s*===\s*['"][a-zA-Z]['"]/g;

  /** @type {Set<number>} */
  const seenLines = new Set();
  /** @type {[number, number][]} */
  const seenSpans = [];
  for (const re of [modKeyRe, singleLetterKeyRe]) {
    let m;
    while ((m = re.exec(cleaned)) !== null) {
      const start = m.index;
      const end = start + m[0].length;
      if (seenSpans.some(([s, e]) => start < e && end > s)) continue;
      const line = lineAt(fullSource, baseOffset + start);
      const endLine = lineAt(fullSource, baseOffset + end);
      if (seenLines.has(line)) continue;
      for (let l = line; l <= endLine; l++) seenLines.add(l);
      seenSpans.push([start, end]);
      const snippet = m[0].replace(/\s+/g, ' ').trim().slice(0, 90);
      out.push({
        file: rel,
        line,
        rule: 'shortcut-registry',
        message: `keyboard chord check outside keymap.ts: ${snippet}`,
      });
    }
  }
  return out;
}

/**
 * Lint one Svelte file using Svelte's compiler parser.
 * @param {string} rel POSIX path relative to ui/ (e.g. "src/routes/query/+page.svelte")
 * @param {string} source
 */
export function lintSvelteFile(rel, source) {
  /** @type {{ file: string, line: number, rule: string, message: string }[]} */
  const violations = [];
  const primitive = isPrimitiveFile(rel);
  const ast = parse(source, { modern: true, filename: rel });

  // 1. Template checks: no-raw-control, primary-is-action, platform-hint
  walkAst(ast.fragment, (node) => {
    if (node.type === 'RegularElement') {
      if (!primitive) {
        if (node.name === 'select' && !elementHasClass(node, 'select')) {
          violations.push({
            file: rel,
            line: lineAt(source, node.start),
            rule: 'no-raw-control',
            message: '<select> without .select class',
          });
        }
        if (node.name === 'input') {
          const typeAttr = (node.attributes ?? []).find(
            (a) => a.type === 'Attribute' && a.name === 'type',
          );
          if (staticAttrText(typeAttr)?.toLowerCase() === 'file') {
            violations.push({
              file: rel,
              line: lineAt(source, node.start),
              rule: 'no-raw-control',
              message: 'raw <input type="file"> outside ui primitives',
            });
          }
        }
        if (node.name === 'dialog') {
          violations.push({
            file: rel,
            line: lineAt(source, node.start),
            rule: 'no-raw-control',
            message: 'raw <dialog> outside ui primitives',
          });
        }
        const roleAttr = (node.attributes ?? []).find(
          (a) => a.type === 'Attribute' && a.name === 'role',
        );
        if (staticAttrText(roleAttr) === 'menu') {
          violations.push({
            file: rel,
            line: lineAt(source, node.start),
            rule: 'no-raw-control',
            message: 'raw role="menu" outside ui primitives',
          });
        }
      }

      for (const attr of node.attributes ?? []) {
        if (attr.type === 'ClassDirective' && attr.name === 'primary') {
          violations.push({
            file: rel,
            line: lineAt(source, attr.start),
            rule: 'primary-is-action',
            message: 'class:primary used for conditional/selected state',
          });
        }
        if (attr.type === 'Attribute' && attr.name === 'class') {
          for (const tag of attrExpressionTags(attr)) {
            if (hasConditionalPrimaryClass(tag.expression)) {
              violations.push({
                file: rel,
                line: lineAt(source, tag.start ?? attr.start),
                rule: 'primary-is-action',
                message: 'conditional class expression toggles primary state',
              });
            }
          }
        }
        if (attr.type === 'Attribute' && /^onkey(?:down|up|press)$/i.test(attr.name)) {
          for (const tag of attrExpressionTags(attr)) {
            const expr = tag.expression;
            if (typeof expr?.start === 'number' && typeof expr?.end === 'number') {
              violations.push(
                ...scanScriptShortcuts(
                  rel,
                  source.slice(expr.start, expr.end),
                  expr.start,
                  source,
                  {
                    isKeyHandler: true,
                  },
                ),
              );
            }
          }
        }
        if (
          attr.type === 'OnDirective' &&
          /^key(?:down|up|press)$/i.test(attr.name) &&
          typeof attr.expression?.start === 'number' &&
          typeof attr.expression?.end === 'number'
        ) {
          violations.push(
            ...scanScriptShortcuts(
              rel,
              source.slice(attr.expression.start, attr.expression.end),
              attr.expression.start,
              source,
              { isKeyHandler: true },
            ),
          );
        }
        if (
          !primitive &&
          !PLATFORM_HINT_EXEMPT_FILES.has(rel) &&
          attr.type === 'Attribute' &&
          (attr.name === 'title' || attr.name === 'aria-label' || attr.name === 'placeholder')
        ) {
          for (const part of attrTextParts(attr)) {
            if (PLATFORM_HINT_TEXT_RE.test(part.text)) {
              violations.push({
                file: rel,
                line: lineAt(source, part.start),
                rule: 'platform-hint',
                message: `hardcoded shortcut hint in ${attr.name} attribute`,
              });
            }
          }
        }
      }
    } else if (
      node.type === 'Component' ||
      node.type === 'SvelteWindow' ||
      node.type === 'SvelteDocument' ||
      node.type === 'SvelteBody'
    ) {
      for (const attr of node.attributes ?? []) {
        if (attr.type === 'ClassDirective' && attr.name === 'primary') {
          violations.push({
            file: rel,
            line: lineAt(source, attr.start),
            rule: 'primary-is-action',
            message: 'class:primary used for conditional/selected state',
          });
        }
        if (attr.type === 'Attribute' && attr.name === 'class') {
          for (const tag of attrExpressionTags(attr)) {
            if (hasConditionalPrimaryClass(tag.expression)) {
              violations.push({
                file: rel,
                line: lineAt(source, tag.start ?? attr.start),
                rule: 'primary-is-action',
                message: 'conditional class expression toggles primary state',
              });
            }
          }
        }
        if (attr.type === 'Attribute' && /^onkey(?:down|up|press)$/i.test(attr.name)) {
          for (const tag of attrExpressionTags(attr)) {
            const expr = tag.expression;
            if (typeof expr?.start === 'number' && typeof expr?.end === 'number') {
              violations.push(
                ...scanScriptShortcuts(
                  rel,
                  source.slice(expr.start, expr.end),
                  expr.start,
                  source,
                  {
                    isKeyHandler: true,
                  },
                ),
              );
            }
          }
        }
        if (
          attr.type === 'OnDirective' &&
          /^key(?:down|up|press)$/i.test(attr.name) &&
          typeof attr.expression?.start === 'number' &&
          typeof attr.expression?.end === 'number'
        ) {
          violations.push(
            ...scanScriptShortcuts(
              rel,
              source.slice(attr.expression.start, attr.expression.end),
              attr.expression.start,
              source,
              { isKeyHandler: true },
            ),
          );
        }
      }
    } else if (node.type === 'Text' && !primitive && !PLATFORM_HINT_EXEMPT_FILES.has(rel)) {
      const text = node.data ?? node.raw ?? '';
      if (PLATFORM_HINT_TEXT_RE.test(text)) {
        violations.push({
          file: rel,
          line: lineAt(source, node.start),
          rule: 'platform-hint',
          message: `hardcoded shortcut hint in template text: ${text.trim().slice(0, 60)}`,
        });
      }
    } else if (
      node.type === 'ExpressionTag' &&
      !primitive &&
      !PLATFORM_HINT_EXEMPT_FILES.has(rel)
    ) {
      // Attribute ExpressionTags are handled above on their parent Attribute node to avoid duplicates.
      const slice = source.slice(node.start, node.end);
      if (PLATFORM_HINT_EXPR_RE.test(slice)) {
        violations.push({
          file: rel,
          line: lineAt(source, node.start),
          rule: 'platform-hint',
          message: `hardcoded shortcut hint in template expression: ${slice.slice(0, 60)}`,
        });
      }
    }
  });

  // 2. Scoped CSS checks: no-literal-style, known-breakpoint
  if (ast.css) {
    walkAst(ast.css, (node) => {
      if (node.type === 'Atrule' && node.name === 'media' && typeof node.prelude === 'string') {
        const mediaWidthPatterns = [
          /(?:min|max)-width\s*:\s*(\d+(?:\.\d+)?)px/gi,
          /\bwidth\s*(?:<=|>=|<|>|=)\s*(\d+(?:\.\d+)?)px/gi,
          /(\d+(?:\.\d+)?)px\s*(?:<=|>=|<|>|=)\s*width\b/gi,
        ];
        for (const re of mediaWidthPatterns) {
          let m;
          while ((m = re.exec(node.prelude)) !== null) {
            const width = Number(m[1]);
            if (!KNOWN_BREAKPOINTS.has(width)) {
              violations.push({
                file: rel,
                line: lineAt(source, node.start),
                rule: 'known-breakpoint',
                message: `unknown media breakpoint ${m[1]}px in @media ${node.prelude}`,
              });
            }
          }
        }
      }
      if (!primitive && node.type === 'Declaration') {
        const prop = String(node.property ?? '').toLowerCase();
        const val = String(node.value ?? '').trim();
        if (!val || val === 'inherit' || val === 'initial' || val === 'unset' || val === 'revert') {
          return;
        }
        if (prop === 'font-size') {
          if (!val.includes('var(') && FONT_SIZE_LITERAL_RE.test(val)) {
            violations.push({
              file: rel,
              line: lineAt(source, node.start),
              rule: 'no-literal-style',
              message: `literal font-size: ${val}`,
            });
          }
        } else if (
          prop === 'border-radius' ||
          (prop.startsWith('border-') && prop.endsWith('-radius'))
        ) {
          const cleaned = val.replace(/\b50%\b/g, '').trim();
          if (!val.includes('var(') && RADIUS_LITERAL_RE.test(cleaned)) {
            violations.push({
              file: rel,
              line: lineAt(source, node.start),
              rule: 'no-literal-style',
              message: `literal ${prop}: ${val}`,
            });
          }
        } else if (prop === 'z-index') {
          if (/^-?\d+$/.test(val)) {
            violations.push({
              file: rel,
              line: lineAt(source, node.start),
              rule: 'no-literal-style',
              message: `literal z-index: ${val}`,
            });
          }
        } else if (SPACING_PROPS.has(prop)) {
          if (NONZERO_PX_RE.test(val)) {
            violations.push({
              file: rel,
              line: lineAt(source, node.start),
              rule: 'no-literal-style',
              message: `literal spacing ${prop}: ${val}`,
            });
          }
        }
      }
    });
  }

  // 3. Script checks: shortcut-registry
  for (const script of [ast.instance, ast.module]) {
    if (script && typeof script.content?.start === 'number') {
      const code = source.slice(script.content.start, script.content.end);
      violations.push(...scanScriptShortcuts(rel, code, script.content.start, source));
    }
  }

  return violations;
}

/**
 * Lint a non-Svelte TypeScript file for unregistered keyboard shortcut checks.
 * @param {string} rel
 * @param {string} source
 */
export function lintScriptFile(rel, source) {
  return scanScriptShortcuts(rel, source, 0, source);
}

/** @param {string} chord */
function normalizeChord(chord) {
  const parts = chord.split('+').map((p) => p.trim());
  const key = (parts.pop() ?? '').toUpperCase();
  const mods = parts
    .map((m) => m[0].toUpperCase() + m.slice(1).toLowerCase())
    .sort()
    .join('+');
  return mods ? `${mods}+${key}` : key;
}

/**
 * Lint keymap.ts for conflicting chord bindings across overlapping scopes.
 * @param {string} rel
 * @param {string} source
 */
export function lintKeymapFile(rel, source) {
  /** @type {{ file: string, line: number, rule: string, message: string }[]} */
  const violations = [];
  const blockMatch = /export\s+const\s+keymap\s*=\s*\{([\s\S]*?)\}\s*as\s+const/.exec(source);
  if (!blockMatch) return violations;

  const blockStart = blockMatch.index + blockMatch[0].indexOf('{') + 1;
  const block = blockMatch[1];
  const entryRe = /['"]([^'"]+)['"]\s*:\s*['"]([^'"]+)['"]/g;
  /** @type {{ id: string, chord: string, norm: string, line: number }[]} */
  const entries = [];
  let m;
  while ((m = entryRe.exec(block)) !== null) {
    entries.push({
      id: m[1],
      chord: m[2],
      norm: normalizeChord(m[2]),
      line: lineAt(source, blockStart + m.index),
    });
  }

  /** @type {Map<string, typeof entries>} */
  const byChord = new Map();
  for (const e of entries) {
    const list = byChord.get(e.norm) ?? [];
    list.push(e);
    byChord.set(e.norm, list);
  }

  for (const [, list] of byChord) {
    if (list.length < 2) continue;
    for (let i = 0; i < list.length; i++) {
      for (let j = i + 1; j < list.length; j++) {
        const a = list[i];
        const b = list[j];
        const [scopeA, actionA] = a.id.split('.');
        const [scopeB, actionB] = b.id.split('.');
        const sameScope = scopeA === scopeB;
        const globalOverlap = GLOBAL_KEYMAP_SCOPES.has(scopeA) || GLOBAL_KEYMAP_SCOPES.has(scopeB);
        const differentAction = actionA !== actionB;
        if (sameScope || globalOverlap || differentAction) {
          violations.push({
            file: rel,
            line: b.line,
            rule: 'shortcut-conflict',
            message: `chord "${b.chord}" conflicts between ${a.id} and ${b.id}`,
          });
        }
      }
    }
  }
  return violations;
}

/** @param {string} dir @returns {string[]} */
function walkFiles(dir) {
  /** @type {string[]} */
  const out = [];
  for (const entry of readdirSync(dir)) {
    const full = join(dir, entry);
    const st = statSync(full);
    if (st.isDirectory()) out.push(...walkFiles(full));
    else out.push(full);
  }
  return out;
}

/**
 * Lint the entire ui/src tree.
 * @param {string} uiRoot
 */
export function lintProject(uiRoot = UI_ROOT) {
  const srcRoot = join(uiRoot, 'src');
  const allFiles = walkFiles(srcRoot).sort();
  /** @type {{ file: string, line: number, rule: string, message: string }[]} */
  const violations = [];

  for (const full of allFiles) {
    const rel = relative(uiRoot, full).split('\\').join('/');
    if (rel.endsWith('.test.ts') || rel.endsWith('.spec.ts') || rel.endsWith('.d.ts')) continue;
    const source = readFileSync(full, 'utf8');
    if (rel.endsWith('.svelte')) {
      violations.push(...lintSvelteFile(rel, source));
    } else if (rel === 'src/lib/keymap.ts') {
      violations.push(...lintKeymapFile(rel, source));
    } else if (rel.endsWith('.ts')) {
      violations.push(...lintScriptFile(rel, source));
    }
  }
  return violations;
}

/**
 * Build a deterministic baseline object from violations.
 * @param {{ file: string, line: number, rule: string, message: string }[]} violations
 */
export function buildBaseline(violations) {
  /** @type {Record<string, Record<string, number>>} */
  const files = {};
  /** @type {Record<string, number>} */
  const totals = {};

  for (const v of violations) {
    totals[v.rule] = (totals[v.rule] ?? 0) + 1;
    files[v.file] ??= {};
    files[v.file][v.rule] = (files[v.file][v.rule] ?? 0) + 1;
  }

  const sortedTotals = Object.fromEntries(
    Object.entries(totals).sort(([a], [b]) => a.localeCompare(b)),
  );
  const sortedFiles = Object.fromEntries(
    Object.entries(files)
      .sort(([a], [b]) => a.localeCompare(b))
      .map(([file, rules]) => [
        file,
        Object.fromEntries(Object.entries(rules).sort(([a], [b]) => a.localeCompare(b))),
      ]),
  );

  return { version: 1, totals: sortedTotals, files: sortedFiles };
}

/**
 * Compare current violations against a shrink-only baseline.
 * @param {{ file: string, line: number, rule: string, message: string }[]} violations
 * @param {{ version: number, totals: Record<string, number>, files: Record<string, Record<string, number>> }} baseline
 */
export function compareBaseline(violations, baseline) {
  const current = buildBaseline(violations);
  /** @type {{ file: string, rule: string, allowed: number, actual: number, samples: typeof violations }[]} */
  const regressions = [];
  /** @type {{ file: string, rule: string, allowed: number, actual: number }[]} */
  const improvements = [];

  const allFiles = new Set([...Object.keys(baseline.files ?? {}), ...Object.keys(current.files)]);
  for (const file of [...allFiles].sort()) {
    const baseRules = baseline.files?.[file] ?? {};
    const curRules = current.files[file] ?? {};
    const rules = new Set([...Object.keys(baseRules), ...Object.keys(curRules)]);
    for (const rule of [...rules].sort()) {
      const allowed = baseRules[rule] ?? 0;
      const actual = curRules[rule] ?? 0;
      if (actual > allowed) {
        regressions.push({
          file,
          rule,
          allowed,
          actual,
          samples: violations.filter((v) => v.file === file && v.rule === rule),
        });
      } else if (actual < allowed) {
        improvements.push({ file, rule, allowed, actual });
      }
    }
  }
  return { current, regressions, improvements };
}

/**
 * Validate baseline schema and ensure `totals` exactly equals the per-rule sums in `files`.
 * @param {any} baseline
 * @returns {string[]}
 */
export function validateBaseline(baseline) {
  /** @type {string[]} */
  const errors = [];
  if (!baseline || typeof baseline !== 'object' || baseline.version !== 1) {
    errors.push('baseline must be an object with version === 1');
    return errors;
  }
  if (!baseline.totals || typeof baseline.totals !== 'object' || Array.isArray(baseline.totals)) {
    errors.push('baseline.totals must be an object');
  }
  if (!baseline.files || typeof baseline.files !== 'object' || Array.isArray(baseline.files)) {
    errors.push('baseline.files must be an object');
  }
  if (errors.length > 0) return errors;

  /** @type {Record<string, number>} */
  const computed = {};
  for (const [file, rules] of Object.entries(baseline.files)) {
    if (!rules || typeof rules !== 'object' || Array.isArray(rules)) {
      errors.push(`baseline.files["${file}"] must be an object`);
      continue;
    }
    for (const [rule, count] of Object.entries(rules)) {
      if (typeof count !== 'number' || !Number.isInteger(count) || count < 0) {
        errors.push(`baseline.files["${file}"]["${rule}"] must be a non-negative integer`);
        continue;
      }
      computed[rule] = (computed[rule] ?? 0) + count;
    }
  }
  const allRules = new Set([...Object.keys(baseline.totals), ...Object.keys(computed)]);
  for (const rule of [...allRules].sort()) {
    const declared = baseline.totals[rule] ?? 0;
    const actual = computed[rule] ?? 0;
    if (declared !== actual) {
      errors.push(
        `baseline.totals["${rule}"] (${declared}) does not match sum of file counts (${actual})`,
      );
    }
  }
  return errors;
}

/**
 * Verify that `nextBaseline` never grew relative to `previousBaseline` (shrink-only).
 * @param {{ version: number, totals: Record<string, number>, files: Record<string, Record<string, number>> }} previousBaseline
 * @param {{ version: number, totals: Record<string, number>, files: Record<string, Record<string, number>> }} nextBaseline
 */
export function compareBaselines(previousBaseline, nextBaseline) {
  /** @type {{ file: string, rule: string, previous: number, next: number }[]} */
  const regressions = [];
  /** @type {{ rule: string, previous: number, next: number }[]} */
  const totalRegressions = [];
  /** @type {{ file: string, rule: string, previous: number, next: number }[]} */
  const reductions = [];

  const allFiles = new Set([
    ...Object.keys(previousBaseline.files ?? {}),
    ...Object.keys(nextBaseline.files ?? {}),
  ]);
  for (const file of [...allFiles].sort()) {
    const prevRules = previousBaseline.files?.[file] ?? {};
    const nextRules = nextBaseline.files?.[file] ?? {};
    const rules = new Set([...Object.keys(prevRules), ...Object.keys(nextRules)]);
    for (const rule of [...rules].sort()) {
      const previous = prevRules[rule] ?? 0;
      const next = nextRules[rule] ?? 0;
      if (next > previous) regressions.push({ file, rule, previous, next });
      else if (next < previous) reductions.push({ file, rule, previous, next });
    }
  }

  const allRules = new Set([
    ...Object.keys(previousBaseline.totals ?? {}),
    ...Object.keys(nextBaseline.totals ?? {}),
  ]);
  for (const rule of [...allRules].sort()) {
    const previous = previousBaseline.totals?.[rule] ?? 0;
    const next = nextBaseline.totals?.[rule] ?? 0;
    if (next > previous) totalRegressions.push({ rule, previous, next });
  }

  return { regressions, totalRegressions, reductions };
}

/**
 * Load the baseline file from a git ref, reporting why it could not be read if absent or invalid.
 * @param {string} ref
 * @param {string} repoRoot
 * @returns {{ ok: true, baseline: { version: number, totals: Record<string, number>, files: Record<string, Record<string, number>> } } | { ok: false, reason: 'unresolvable-ref' | 'missing-baseline' | 'invalid-baseline', error: string }}
 */
export function readBaselineFromGit(ref, repoRoot) {
  if (!ref || !ref.trim()) {
    return {
      ok: false,
      reason: 'unresolvable-ref',
      error: 'git ref for shrink check must not be empty',
    };
  }
  try {
    execFileSync('git', ['rev-parse', '--verify', '--quiet', `${ref}^{commit}`], {
      cwd: repoRoot,
      encoding: 'utf8',
      stdio: ['ignore', 'pipe', 'pipe'],
    });
  } catch {
    return {
      ok: false,
      reason: 'unresolvable-ref',
      error: `git ref "${ref}" could not be resolved`,
    };
  }
  let raw;
  try {
    raw = execFileSync('git', ['show', `${ref}:ui/scripts/design-lint-baseline.json`], {
      cwd: repoRoot,
      encoding: 'utf8',
      stdio: ['ignore', 'pipe', 'pipe'],
    });
  } catch {
    return {
      ok: false,
      reason: 'missing-baseline',
      error: `git ref "${ref}" does not contain ui/scripts/design-lint-baseline.json`,
    };
  }
  try {
    const baseline = JSON.parse(raw);
    const schemaErrors = validateBaseline(baseline);
    if (schemaErrors.length > 0) {
      return {
        ok: false,
        reason: 'invalid-baseline',
        error: `baseline at git ref "${ref}" is invalid: ${schemaErrors.join('; ')}`,
      };
    }
    return { ok: true, baseline };
  } catch (e) {
    return {
      ok: false,
      reason: 'invalid-baseline',
      error: `baseline at git ref "${ref}" is not valid JSON: ${e instanceof Error ? e.message : String(e)}`,
    };
  }
}

/**
 * Check `baseline` for shrink-only compliance against a git ref.
 * - When `requireBase` is true (`--check-shrink` or `--base=...`), an unresolvable ref or
 *   missing baseline fails.
 * - When `requireBase` is false (default auto-comparison), an unresolvable ref or missing
 *   baseline skips cleanly so a branch introducing the baseline for the first time can pass.
 * - A corrupt/invalid base baseline or any growth always fails.
 * @param {{
 *   baseline: { version: number, totals: Record<string, number>, files: Record<string, Record<string, number>> },
 *   repoRoot: string,
 *   shrinkRef: string,
 *   requireBase: boolean,
 *   readFromGit?: typeof readBaselineFromGit,
 * }} opts
 */
export function checkShrinkAgainstGit({
  baseline,
  repoRoot,
  shrinkRef,
  requireBase,
  readFromGit = readBaselineFromGit,
}) {
  const res = readFromGit(shrinkRef, repoRoot);
  if (!res.ok) {
    if (res.reason === 'invalid-baseline' || requireBase) {
      return { ok: false, skipped: false, error: res.error, shrink: null };
    }
    return { ok: true, skipped: true, error: null, shrink: null };
  }
  const shrink = compareBaselines(res.baseline, baseline);
  if (shrink.regressions.length > 0 || shrink.totalRegressions.length > 0) {
    return {
      ok: false,
      skipped: false,
      error: `design-lint baseline grew relative to ${shrinkRef} (shrink-only violation):`,
      shrink,
    };
  }
  return { ok: true, skipped: false, error: null, shrink };
}

const USAGE = [
  'Usage: node scripts/design-lint.mjs [options]',
  'Options:',
  '  --check-shrink[=<ref>]   Require git ref (default DESIGN_LINT_BASE or origin/main) to resolve and contain a baseline',
  '  --base=<ref>             Override git ref for shrink comparison (requires ref to resolve and contain a baseline)',
  '  --update-baseline        Tighten baseline (shrink-only)',
  '  --init-baseline          Create initial baseline (requires --force if present)',
  '  --force                  Allow --init-baseline to overwrite an existing baseline',
  '  --allow-slack            Allow stale baseline slack without failing',
  '  --json                   Print violations as JSON',
].join('\n');

const SIMPLE_FLAGS = new Set([
  '--json',
  '--init-baseline',
  '--force',
  '--update-baseline',
  '--allow-slack',
]);

/**
 * Parse and strictly validate CLI arguments.
 * Rejects bare `--base`, empty `--base=` / `--check-shrink=`, conflicting refs, and unknown flags.
 * @param {string[]} argv
 */
export function parseCliArgs(argv) {
  const flags = new Set();
  let requireBase = false;
  /** @type {string | null} */
  let explicitShrinkRef = null;

  /** @param {string} ref */
  const setExplicitRef = (ref) => {
    if (explicitShrinkRef !== null && explicitShrinkRef !== ref) {
      return `conflicting git refs: "${explicitShrinkRef}" vs "${ref}"`;
    }
    explicitShrinkRef = ref;
    return null;
  };

  for (const arg of argv) {
    if (SIMPLE_FLAGS.has(arg)) {
      flags.add(arg);
      continue;
    }
    if (arg === '--check-shrink') {
      requireBase = true;
      continue;
    }
    if (arg.startsWith('--check-shrink=')) {
      const ref = arg.slice('--check-shrink='.length);
      if (!ref.trim()) {
        return { ok: false, error: '--check-shrink= requires a non-empty git ref' };
      }
      requireBase = true;
      const err = setExplicitRef(ref);
      if (err) return { ok: false, error: err };
      continue;
    }
    if (arg === '--base') {
      return { ok: false, error: '--base requires a git ref (use --base=<ref>)' };
    }
    if (arg.startsWith('--base=')) {
      const ref = arg.slice('--base='.length);
      if (!ref.trim()) {
        return { ok: false, error: '--base= requires a non-empty git ref' };
      }
      requireBase = true;
      const err = setExplicitRef(ref);
      if (err) return { ok: false, error: err };
      continue;
    }
    return { ok: false, error: `unknown argument: ${arg}` };
  }

  return { ok: true, flags, requireBase, explicitShrinkRef };
}

function main() {
  const parsed = parseCliArgs(process.argv.slice(2));
  if (!parsed.ok) {
    console.error(`design-lint usage error: ${parsed.error}\n\n${USAGE}`);
    process.exit(2);
  }
  const { flags: args, requireBase, explicitShrinkRef } = parsed;

  if (args.has('--json')) {
    const violations = lintProject(UI_ROOT);
    console.log(JSON.stringify(violations, null, 2));
    return;
  }

  if (args.has('--init-baseline')) {
    if (existsSync(DEFAULT_BASELINE_PATH) && !args.has('--force')) {
      console.error(
        `Refusing to overwrite existing baseline at ${DEFAULT_BASELINE_PATH}. Use --update-baseline to tighten, or pass --force explicitly.`,
      );
      process.exit(1);
    }
    const violations = lintProject(UI_ROOT);
    const next = buildBaseline(violations);
    writeFileSync(DEFAULT_BASELINE_PATH, JSON.stringify(next, null, 2) + '\n');
    console.log(`Wrote baseline (${violations.length} total entries) to ${DEFAULT_BASELINE_PATH}`);
    return;
  }

  if (!existsSync(DEFAULT_BASELINE_PATH)) {
    console.error(
      `Missing baseline file at ${DEFAULT_BASELINE_PATH}. Run with --init-baseline to create it.`,
    );
    process.exit(1);
  }

  const baseline = JSON.parse(readFileSync(DEFAULT_BASELINE_PATH, 'utf8'));
  const schemaErrors = validateBaseline(baseline);
  if (schemaErrors.length > 0) {
    console.error('design-lint baseline is invalid:');
    for (const err of schemaErrors) console.error(`  ${err}`);
    process.exit(1);
  }

  if (!args.has('--update-baseline')) {
    const repoRoot = resolve(UI_ROOT, '..');
    const shrinkRef =
      explicitShrinkRef !== null
        ? explicitShrinkRef
        : (process.env.DESIGN_LINT_BASE ?? 'origin/main');
    const shrinkCheck = checkShrinkAgainstGit({
      baseline,
      repoRoot,
      shrinkRef,
      requireBase,
    });
    if (!shrinkCheck.ok) {
      console.error(shrinkCheck.error);
      if (shrinkCheck.shrink) {
        for (const r of shrinkCheck.shrink.totalRegressions) {
          console.error(`  total [${r.rule}]: ${r.next} > ${shrinkRef} ${r.previous}`);
        }
        for (const r of shrinkCheck.shrink.regressions) {
          console.error(`  ${r.file} [${r.rule}]: ${r.next} > ${shrinkRef} ${r.previous}`);
        }
      }
      process.exit(1);
    }
  }

  const violations = lintProject(UI_ROOT);
  const { current, regressions, improvements } = compareBaseline(violations, baseline);

  if (args.has('--update-baseline')) {
    if (regressions.length > 0) {
      console.error('Refusing to update baseline: violations increased in:');
      for (const r of regressions) {
        console.error(`  ${r.file} [${r.rule}]: ${r.actual} > baseline ${r.allowed}`);
      }
      process.exit(1);
    }
    writeFileSync(DEFAULT_BASELINE_PATH, JSON.stringify(current, null, 2) + '\n');
    console.log(`Tightened baseline (${violations.length} total entries).`);
    return;
  }

  if (regressions.length > 0) {
    console.error(`design-lint failed with ${regressions.length} regression(s):`);
    for (const r of regressions) {
      console.error(`\n  ${r.file} [${r.rule}]: ${r.actual} violation(s) (baseline: ${r.allowed})`);
      for (const s of r.samples.slice(0, 10)) {
        console.error(`    line ${s.line}: ${s.message}`);
      }
      if (r.samples.length > 10) {
        console.error(`    ... and ${r.samples.length - 10} more`);
      }
    }
    process.exit(1);
  }

  const total = violations.length;
  const saved = improvements.reduce((sum, x) => sum + (x.allowed - x.actual), 0);
  if (saved > 0 && !args.has('--allow-slack')) {
    console.error(
      `design-lint failed: baseline has stale slack (${saved} fewer violation(s) than baselined). Run \`node scripts/design-lint.mjs --update-baseline\` to lock in the reduction:`,
    );
    for (const imp of improvements.slice(0, 20)) {
      console.error(`  ${imp.file} [${imp.rule}]: ${imp.actual} < baseline ${imp.allowed}`);
    }
    if (improvements.length > 20) {
      console.error(`  ... and ${improvements.length - 20} more`);
    }
    process.exit(1);
  }

  console.log(`design-lint passed (${total} baselined violations, 0 regressions, 0 stale slack).`);
}

if (process.argv[1] && fileURLToPath(import.meta.url) === resolve(process.argv[1])) {
  main();
}
