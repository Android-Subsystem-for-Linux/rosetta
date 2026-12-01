import pathBrowserify from "path-browserify";

export const posix = pathBrowserify.posix;
export const resolve = pathBrowserify.posix.resolve;
export const normalize = pathBrowserify.posix.normalize;
export const isAbsolute = pathBrowserify.posix.isAbsolute;
export const join = pathBrowserify.posix.join;
export const dirname = pathBrowserify.posix.dirname;
export const basename = pathBrowserify.posix.basename;
export const sep = pathBrowserify.posix.sep;

export default pathBrowserify.posix;
