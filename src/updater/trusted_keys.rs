//! Vertrauenswürdige öffentliche Update-Schlüssel (Ed25519), erzeugt mit
//! `tools/argus_sign keygen`. Öffentliche Schlüssel dürfen öffentlich sein: Mit ihnen
//! lassen sich Signaturen nur prüfen, nicht erzeugen. Die privaten Schlüssel liegen
//! ausschließlich beim Herausgeber (Primary: GitHub-Secret, Recovery: offline).

use super::KeyRole;

pub const TRUSTED_KEYS: &[(KeyRole, &str)] = &[
    (KeyRole::Primary, "4b13e27c63c9a735a58c2665bbeb0e78550104861fdb3d85ab92e88931c9e0db"),
    (KeyRole::Recovery, "11595109d4521379b470b1dd38943741c4db4ef9e385eae64160bbfb9fcdb1e5"),
];
