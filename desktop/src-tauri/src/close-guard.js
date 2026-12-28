// Browse marks each dirty form. Mappings and Shapes expose their navigation
// guards on the page, including pending fields and work that can still commit.
(() => {
  if (document.querySelector('[data-mapping-run="true"]')) return 'run';
  if (document.querySelector('[data-confirm-leave="true"], [data-edit-form][data-dirty="true"]')) {
    return 'edits';
  }
  return 'clean';
})();
