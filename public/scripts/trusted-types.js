// Trusted Types: with `require-trusted-types-for 'script'` in the Content-Security-Policy, the
// browser refuses strings at every sink that would parse them as markup or code (innerHTML,
// outerHTML, insertAdjacentHTML, DOMParser, eval, script URLs ...) unless a policy vouches for
// them. This file defines the only policy the page has, `default`, and it vouches for exactly one
// thing: script URLs on this origin, which `main.js` (deferred scripts), the service worker
// registration, the canvas worker and zip.js's blob worker need.
//
// It has no createHTML and no createScript, so assigning any string to innerHTML throws. Build
// DOM with createElement/textContent or clone a <template> instead.
if (window.trustedTypes && trustedTypes.createPolicy) {
    trustedTypes.createPolicy('default', {
        createScriptURL: url => {
            // Blob URLs carry the origin that created them.
            if (new URL(url, location.href).origin === location.origin) return url;
            throw new TypeError(`Refusing to load script from another origin: ${url}`);
        }
    });
}
