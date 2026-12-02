import '../shared/tokens.css';
import '../shared/subtitle.css';
import './caption.css';
import { mount } from '../shared/mount';
import { Caption } from './Caption';

// Without the platform there is no page to show why.
mount(<Caption />).catch(console.error);
