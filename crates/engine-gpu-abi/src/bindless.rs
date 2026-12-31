//! Shared Set 0 resource kinds, sampler slots and pipeline push budget.

pub const PUSH_BYTES: u32 = 128;

#[derive(Clone, Copy, Debug)]
#[repr(u32)]
pub enum Binding {
    Sampled = 0,
    Storage = 1,
    Samplers = 2,
}

pub const BINDINGS: [Binding; 3] = [Binding::Sampled, Binding::Storage, Binding::Samplers];

#[derive(Clone, Copy, Debug)]
pub enum Sampler {
    AnisoRepeat,
    NearestClamp,
    AnisoClamp,
    LinearClamp,
}

pub const SAMPLERS: [(&str, Sampler); 4] = [
    ("SAMPLER_ANISO_REPEAT", Sampler::AnisoRepeat),
    ("SAMPLER_NEAREST_CLAMP", Sampler::NearestClamp),
    ("SAMPLER_ANISO_CLAMP", Sampler::AnisoClamp),
    ("SAMPLER_LINEAR_CLAMP", Sampler::LinearClamp),
];
