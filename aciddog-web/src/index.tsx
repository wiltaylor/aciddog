/* @refresh reload */
import { render } from 'solid-js/web';

import 'devicon/devicon.min.css';
// Forge design system (tokens first), then the component + widget styles.
import '@forge/tokens/fonts.css';
import '@forge/tokens/tokens.css';
import '@forge/tokens/base.css';
import '@forge/ui/styles.css';
import '@forge/chat/styles.css';
import '@forge/term/styles.css';
import '@forge/desktop/styles.css';
// Project-owned styles layered on top (pane hosts, login, mobile).
import './forge/custom.css';

import App from './App';

const root = document.getElementById('root');
if (!root) throw new Error('Root element #root not found');

render(() => <App />, root);
