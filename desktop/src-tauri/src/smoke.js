(() => {
  if (!document.querySelector('[data-current-dataset]')?.dataset.currentDataset) return false;
  const gl = document.createElement('canvas').getContext('webgl2');
  if (!gl) return false;
  const pixel = new Uint8Array(4);
  gl.clearColor(1, 0, 0, 1);
  gl.clear(gl.COLOR_BUFFER_BIT);
  gl.readPixels(0, 0, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, pixel);
  return gl.getError() === gl.NO_ERROR && pixel.join() === '255,0,0,255';
})();
