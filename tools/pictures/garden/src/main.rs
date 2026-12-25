mod garden;

use garden::{Garden, Plant};

fn main() {
    let mut garden = Garden::at(22);

    garden.plant("pond", Plant::Moonflower { petals: 7 });

    println!("{:.2}", garden.glow());
}
