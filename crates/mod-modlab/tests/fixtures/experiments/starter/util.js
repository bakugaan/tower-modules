// A second module file: main.js imports it relatively ('./util.js'); the shell serves it from the same folder.
export const plural = (n, one, many) => `${n} ${n === 1 ? one : many}`;
