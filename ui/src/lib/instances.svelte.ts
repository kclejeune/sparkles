import type { ServerInstances } from './api';

export const instances = $state<{ list: ServerInstances | null }>({ list: null });

export function environmentLabel(env: string | null) {
  return env === 'prod' ? 'Production' : env;
}

export function currentLabel() {
  const current = instances.list?.current;
  return current?.environment ? `${current.name} · ${environmentLabel(current.environment)}` : '';
}

export function confirmWrite(question: string) {
  const badge = currentLabel();
  return window.confirm(badge ? `${badge}\n\n${question}` : question);
}
