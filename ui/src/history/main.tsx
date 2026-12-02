import '../shared/tokens.css';
import { mount } from '../shared/mount';
import { History } from './History';

// Without the platform there is no page to show why.
mount(<History />).catch(console.error);
