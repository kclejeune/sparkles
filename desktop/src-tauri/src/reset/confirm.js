// This document lives in a separate native window with no workbench bridge.
((phrase, label) => {
  const setup = () => {
    document.body.style.cssText = 'font: 15px system-ui; padding: 18px; color-scheme: light dark';
    const prompt = document.createElement('label');
    prompt.textContent = 'Type ' + phrase + ' exactly to continue.';
    const input = document.createElement('input');
    input.spellcheck = false;
    input.autocomplete = 'off';
    input.style.cssText = 'display:block; width:100%; font: 16px monospace; margin: 20px 0; padding: 6px';
    prompt.append(input);
    const cancel = document.createElement('button');
    cancel.textContent = 'Cancel';
    cancel.onclick = () => location.replace('https://cancel.invalid/');
    const submit = document.createElement('button');
    submit.style.cssText = 'background:#b42318;color:white;margin-left:10px;padding:6px 12px';
    submit.textContent = label;
    submit.disabled = true;
    input.oninput = () => { submit.disabled = input.value !== phrase; };
    submit.onclick = () => {
      if (input.value === phrase) location.replace('https://confirm.invalid/');
    };
    document.body.replaceChildren(prompt, cancel, submit);
    cancel.focus();
  };
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', setup);
  else setup();
})(__PHRASE__, __ACTION__);
