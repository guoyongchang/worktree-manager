(function () {
  try {
    var t = localStorage.getItem('theme');
    if (t) document.documentElement.setAttribute('data-theme', t);
  } catch (_e) {
    // Ignore storage access errors in restricted contexts
  }
})();
