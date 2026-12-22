//! Conversion de fréquence d'un son mono, au fil de l'eau.

use rubato::audioadapter_buffers::direct::InterleavedSlice;
use rubato::{Fft, FixedSync, Indexing, Resampler as _};

/// Taille d'un bloc donné au convertisseur.
const CHUNK: usize = 1024;

/// Convertit un son mono d'une fréquence à une autre : [`Resampler::push`] au
/// fur et à mesure, [`Resampler::finish`] pour la fin.
pub struct Resampler {
    /// `None` : les deux fréquences sont les mêmes.
    fft: Option<Fft<f32>>,
    input: Vec<f32>,
    output: Vec<f32>,
    /// Retard du filtre, encore à retirer du début.
    delay: usize,
    ratio: f64,
    taken: usize,
    given: usize,
}

impl Resampler {
    pub fn new(from: u32, to: u32) -> Result<Self, String> {
        let fft = if from == to {
            None
        } else {
            let fft = Fft::<f32>::new(from as usize, to as usize, CHUNK, 1, FixedSync::Input)
                .map_err(|e| e.to_string())?;
            Some(fft)
        };
        let delay = fft.as_ref().map_or(0, |f| f.output_delay());
        let output = vec![0.0; fft.as_ref().map_or(0, |f| f.output_frames_max())];
        Ok(Self {
            fft,
            input: Vec::new(),
            output,
            delay,
            ratio: f64::from(to) / f64::from(from),
            taken: 0,
            given: 0,
        })
    }

    /// Ajoute à `out` ce que `samples` permet de produire.
    pub fn push(&mut self, samples: &[f32], out: &mut Vec<f32>) -> Result<(), String> {
        self.taken += samples.len();
        if self.fft.is_none() {
            out.extend_from_slice(samples);
            self.given += samples.len();
            return Ok(());
        }
        self.input.extend_from_slice(samples);
        while self
            .fft
            .as_ref()
            .is_some_and(|f| self.input.len() >= f.input_frames_next())
        {
            self.step(None, out)?;
        }
        Ok(())
    }

    /// La fin : ce qui reste dans le filtre. La longueur totale suit le
    /// rapport des fréquences.
    pub fn finish(mut self, out: &mut Vec<f32>) -> Result<(), String> {
        if self.fft.is_none() {
            return Ok(());
        }
        let wanted = (self.taken as f64 * self.ratio).round() as usize;
        while self.given < wanted {
            let left = self.input.len();
            self.step(Some(left), out)?;
        }
        Ok(())
    }

    /// Un bloc ; `partial` : ce qui reste, moins qu'un bloc entier (le reste
    /// est du silence).
    fn step(&mut self, partial: Option<usize>, out: &mut Vec<f32>) -> Result<(), String> {
        let Some(fft) = self.fft.as_mut() else {
            return Ok(());
        };
        let need = fft.input_frames_next();
        if self.input.len() < need {
            self.input.resize(need, 0.0);
        }
        let input =
            InterleavedSlice::new(&self.input[..need], 1, need).map_err(|e| e.to_string())?;
        let room = self.output.len();
        let mut output =
            InterleavedSlice::new_mut(&mut self.output, 1, room).map_err(|e| e.to_string())?;
        let indexing = partial.map(|left| Indexing {
            input_offset: 0,
            output_offset: 0,
            partial_len: Some(left),
            active_channels_mask: None,
        });
        let (used, made) = fft
            .process_into_buffer(&input, &mut output, indexing.as_ref())
            .map_err(|e| e.to_string())?;
        self.input.drain(..used.min(self.input.len()));
        let skip = self.delay.min(made);
        self.delay -= skip;
        // Jamais plus que la longueur attendue à la fin.
        let limit = if partial.is_some() {
            ((self.taken as f64 * self.ratio).round() as usize).saturating_sub(self.given)
        } else {
            usize::MAX
        };
        let kept = (made - skip).min(limit);
        out.extend_from_slice(&self.output[skip..skip + kept]);
        self.given += kept;
        Ok(())
    }
}
