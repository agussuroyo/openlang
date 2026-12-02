import '../shared/tokens.css';
import './settings.css';
import { mount } from '../shared/mount';
import { App } from './App';

// Without the platform there is no page to show why.
mount(<App />).catch(console.error);
