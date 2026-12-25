# Moon Garden

<p align="center"><img src="docs/moon.png" alt="the garden at night"></p>

A garden that glows only while **nobody is looking**. It is small, *quiet*, and
has `no dependencies`. See [how it grows](#growing).

## Growing

```rust
let mut garden = Garden::at(22);

garden.plant("pond", Plant::Moonflower { petals: 7 });

println!("{:.2}", garden.glow());
```

| Plant | Glow | Opens at |
|:------|:----:|---------:|
| Moonflower | `mint` | 21:00 |
| Night phlox | `lavender` | 22:30 |
| Ghost fern | `blue` | 00:15 |

> [!TIP]
> Water after dusk: light travels further through wet leaves.

- [x] Grow in the dark
- [ ] Attract moths

Light fades with distance: $I = \frac{P}{4\pi r^2}$
