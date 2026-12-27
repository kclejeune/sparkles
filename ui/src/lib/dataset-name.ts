// Matches catalog::valid_name and catalog::check_new_name. Existing datasets may
// predate a reserved route, so apply this only when assigning a new name.
export const validDatasetName = (name: string) =>
  /^[A-Za-z0-9_-][A-Za-z0-9_.-]{0,63}$/.test(name) && name !== 'ui' && name !== 'storage';

export const datasetNameHint =
  'Use 1 to 64 ASCII letters, digits, “_”, “-” or “.”, without a leading dot. The names “ui” and “storage” are reserved.';
