/* @refresh reload */
import { render } from 'solid-js/web';

import './forge/colors_and_type.css';
import './forge/console.css';

import App from './App';

const root = document.getElementById('root');
if (!root) throw new Error('Root element #root not found');

render(() => <App />, root);
