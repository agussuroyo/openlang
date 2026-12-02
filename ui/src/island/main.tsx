import '../shared/tokens.css';
import './island.css';
import { mount } from '../shared/mount';
import { Island } from './Island';

// Without the platform there is no page to show why.
mount(<Island />).catch(console.error);
