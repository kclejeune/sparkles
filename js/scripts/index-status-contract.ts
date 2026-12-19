import type { components } from '../client/src/openapi.js';

// A disabled index may carry diagnostics. Enabled indexes keep their specific fields.
export function spatialStatus(status: components['schemas']['GeoStatus']) {
  return status.enabled ? status.rows.base : status.degradedIndexes?.[0]?.reason;
}

export function textStatus(status: components['schemas']['TextStatus']) {
  return status.enabled ? status.docs : status.degradedIndexes?.[0]?.reason;
}
