// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
// Reviewed official npm archive metadata; no installation and no redistribution.
export const version = '1.20261201.1';
export const compatibilityDate = '2026-12-01';
export const runtimeVersion = `workerd ${compatibilityDate}`;
export const schemaHash = '76076ef02f4117054b891907d48edea0d636cd34966ed076fe4db84a6cf48671';
const schema = {name:'workerd',member:'package/workerd.capnp',file:'workerd.capnp',
  integrity:'HbaelaaUD7TvytkuIadqsHyHIV95bIdP9GCFKhcPFc1hsvBXNOAhC97cpgl9YLlWuql2AGBFzchyjxmjQv5Biw=='};
const binaries = {
  x64:{name:'@cloudflare/workerd-linux-64',integrity:'Y+ON1Pd7EFHZXu82kSHC+8/+tcBuSxGPEW0jGU6YC0xk4iY3iieHcDYe9vQDD/NulBZDNqN4eOKJHj8SVR5plQ=='},
  arm64:{name:'@cloudflare/workerd-linux-arm64',integrity:'9uTVy8ArDk4hvSUlNv03tZP5la9pXPJUw50STbT2UOT40OmDEN8m/ZGAqyOB0Kki7bJwrJGBzZnTyL0x5gGFRQ=='}
};
export function archives(arch) {
  if (!Object.hasOwn(binaries,arch)) throw Error('unsupported workerd architecture');
  return [schema,{...binaries[arch],member:'package/bin/workerd',file:'workerd'}];
}
export function archiveUrl(name) {
  return `https://registry.npmjs.org/${name}/-/${name.split('/').at(-1)}-${version}.tgz`;
}
