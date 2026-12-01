import type { Status } from './types';

/** A session is running and captions come in. */
export const isLive = (status: Status) => status.state === 'listening';
