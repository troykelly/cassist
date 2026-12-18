// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
// Reviewed official npm archive metadata; no installation and no redistribution.
export const version = '1.20261201.1';
export const compatibilityDate = '2026-12-01';
export const runtimeVersion = `workerd ${compatibilityDate}`;
export const schemaHash = '76076ef02f4117054b891907d48edea0d636cd34966ed076fe4db84a6cf48671';
const schema = {name:'workerd',member:'package/workerd.capnp',file:'workerd.capnp',size:1_305_323,
  integrity:'HbaelaaUD7TvytkuIadqsHyHIV95bIdP9GCFKhcPFc1hsvBXNOAhC97cpgl9YLlWuql2AGBFzchyjxmjQv5Biw=='};
const binaries = {
  x64:{name:'@cloudflare/workerd-linux-64',size:51_603_279,sha256:'f830dc2a92edec2015b07b89261426fa10b8c09398435ef98dd74d5b2c5194b1',
    integrity:'Y+ON1Pd7EFHZXu82kSHC+8/+tcBuSxGPEW0jGU6YC0xk4iY3iieHcDYe9vQDD/NulBZDNqN4eOKJHj8SVR5plQ=='},
  arm64:{name:'@cloudflare/workerd-linux-arm64',size:51_184_243,sha256:'c26b406f6c538733192eae9c8436492e293604b0bcd5d4a39edaf03cac0e4578',
    integrity:'9uTVy8ArDk4hvSUlNv03tZP5la9pXPJUw50STbT2UOT40OmDEN8m/ZGAqyOB0Kki7bJwrJGBzZnTyL0x5gGFRQ=='}
};
export function archives(arch) {
  if (!Object.hasOwn(binaries,arch)) throw Error('unsupported workerd architecture');
  return [schema,{...binaries[arch],member:'package/bin/workerd',file:'workerd'}];
}
export const binaryHash = arch => binaries[arch]?.sha256;
export function archiveUrl(name) {
  return `https://registry.npmjs.org/${name}/-/${name.split('/').at(-1)}-${version}.tgz`;
}
