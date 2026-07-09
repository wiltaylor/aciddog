// A CodeMirror 6 theme built from the Forge design tokens, so the code viewer
// matches the rest of the app (and follows the light/dark toggle, since chrome
// colors are `var(--…)` and syntax colors are `var(--code-…)` defined in
// custom.css). Replaces @codemirror/theme-one-dark.

import { EditorView } from '@codemirror/view';
import { HighlightStyle, syntaxHighlighting } from '@codemirror/language';
import { tags as t } from '@lezer/highlight';

const chrome = EditorView.theme(
  {
    '&': {
      color: 'var(--fg-1)',
      backgroundColor: 'var(--bg-0)',
      fontFamily: 'var(--font-mono)',
    },
    '.cm-content': { caretColor: 'var(--accent)' },
    '.cm-cursor, .cm-dropCursor': { borderLeftColor: 'var(--accent)' },
    '&.cm-focused .cm-selectionBackground, .cm-selectionBackground, .cm-content ::selection': {
      backgroundColor: 'var(--accent-bg)',
    },
    '.cm-activeLine': { backgroundColor: 'var(--bg-1)' },
    '.cm-gutters': {
      backgroundColor: 'var(--bg-0)',
      color: 'var(--fg-3)',
      border: 'none',
      borderRight: '1px solid var(--border-subtle)',
    },
    '.cm-activeLineGutter': { backgroundColor: 'var(--bg-1)', color: 'var(--fg-1)' },
    '.cm-foldPlaceholder': {
      backgroundColor: 'var(--bg-2)',
      border: 'none',
      color: 'var(--fg-2)',
    },
    '.cm-matchingBracket, &.cm-focused .cm-matchingBracket': {
      backgroundColor: 'var(--accent-bg)',
      outline: '1px solid var(--accent)',
    },
    '.cm-selectionMatch': { backgroundColor: 'var(--bg-2)' },
    '.cm-searchMatch': {
      backgroundColor: 'var(--warning-bg)',
      outline: '1px solid var(--warning)',
    },
    '.cm-tooltip': {
      backgroundColor: 'var(--bg-1)',
      border: '1px solid var(--border)',
      color: 'var(--fg-0)',
    },
    '.cm-panels': { backgroundColor: 'var(--bg-1)', color: 'var(--fg-1)' },
  },
  { dark: true },
);

const highlight = HighlightStyle.define([
  {
    tag: [
      t.keyword,
      t.modifier,
      t.controlKeyword,
      t.moduleKeyword,
      t.definitionKeyword,
      t.operatorKeyword,
    ],
    color: 'var(--code-keyword)',
  },
  { tag: [t.string, t.special(t.string), t.regexp], color: 'var(--code-string)' },
  { tag: [t.number, t.bool, t.null, t.atom], color: 'var(--code-number)' },
  {
    tag: [t.constant(t.variableName), t.standard(t.variableName)],
    color: 'var(--code-constant)',
  },
  {
    tag: [t.comment, t.lineComment, t.blockComment, t.docComment],
    color: 'var(--code-comment)',
    fontStyle: 'italic',
  },
  {
    tag: [t.function(t.variableName), t.function(t.propertyName), t.labelName],
    color: 'var(--code-function)',
  },
  {
    tag: [t.typeName, t.className, t.namespace, t.definition(t.typeName)],
    color: 'var(--code-type)',
  },
  { tag: [t.variableName], color: 'var(--code-variable)' },
  { tag: [t.propertyName, t.attributeValue], color: 'var(--code-property)' },
  {
    tag: [t.operator, t.punctuation, t.separator, t.bracket, t.derefOperator],
    color: 'var(--code-punct)',
  },
  { tag: [t.tagName, t.angleBracket], color: 'var(--code-tag)' },
  { tag: [t.attributeName], color: 'var(--code-attr)' },
  { tag: [t.meta, t.processingInstruction, t.documentMeta], color: 'var(--fg-3)' },
  { tag: [t.heading], color: 'var(--code-keyword)', fontWeight: 'bold' },
  { tag: [t.link, t.url], color: 'var(--code-function)', textDecoration: 'underline' },
  { tag: [t.strong], fontWeight: 'bold' },
  { tag: [t.emphasis], fontStyle: 'italic' },
  { tag: [t.strikethrough], textDecoration: 'line-through' },
  { tag: [t.invalid], color: 'var(--danger-fg)' },
]);

export const forgeTheme = [chrome, syntaxHighlighting(highlight)];
