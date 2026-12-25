//! A garden that glows only while nobody is looking.

use std::collections::HashMap;

/// The hour the first flowers open.
const DUSK: u32 = 21;

#[derive(Debug, Clone, PartialEq)]
pub enum Plant {
    Moonflower { petals: u8 },
    NightPhlox,
    GhostFern,
}

pub struct Garden {
    beds: HashMap<String, Vec<Plant>>,
    hour: u32,
    watched: bool,
}

impl Garden {
    pub fn at(hour: u32) -> Self {
        Self { beds: HashMap::new(), hour, watched: false }
    }

    pub fn plant(&mut self, bed: &str, plant: Plant) {
        self.beds.entry(bed.to_string()).or_default().push(plant);
    }

    /// The light of every plant that is open by now.
    pub fn glow(&self) -> f32 {
        if self.watched {
            return 0.0;
        }

        let open = self.beds.values().flatten().filter(|p| p.opens_at() <= self.hour);

        open.map(Plant::glow).sum()
    }
}

impl Plant {
    fn opens_at(&self) -> u32 {
        match self {
            Plant::Moonflower { .. } => DUSK,

            Plant::NightPhlox => DUSK + 1,

            Plant::GhostFern => 24,
        }
    }

    /// How brightly it glows, from 0.0 to 1.0.
    fn glow(&self) -> f32 {
        match self {
            Plant::Moonflower { petals } => f32::from(*petals) / 10.0,

            _ => 0.35,
        }
    }
}
