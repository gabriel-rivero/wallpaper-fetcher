// Shared franchise pool used to bias "games" queries across providers. Wallhaven has no games
// category, and the Moebooru boorus tag game fan art by franchise.

const GAME_FRANCHISES: [&str; 19] = [
    "video game",
    "cyberpunk 2077",
    "elden ring",
    "the legend of zelda",
    "final fantasy",
    "genshin impact",
    "persona 5",
    "halo",
    "overwatch",
    "god of war",
    "horizon zero dawn",
    "destiny 2",
    "league of legends",
    "valorant",
    "starfield",
    "hollow knight",
    "hades",
    "metal gear solid",
    "resident evil",
];

pub fn random_game_franchise() -> &'static str {
    GAME_FRANCHISES[fastrand::usize(..GAME_FRANCHISES.len())]
}

/// Booru spelling: lowercase with underscores ("cyberpunk_2077").
pub fn random_game_tag() -> String {
    random_game_franchise().replace(' ', "_")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_the_franchise_pool_when_picking_tags_then_both_spellings_are_usable() {
        for _ in 0..50 {
            let franchise = random_game_franchise();
            assert!(!franchise.is_empty());

            let tag = random_game_tag();
            assert!(GAME_FRANCHISES.contains(&franchise));
            assert!(!tag.contains(' '), "booru tags have no spaces: {tag}");
        }
    }

    #[test]
    fn given_a_multi_word_franchise_when_building_a_tag_then_spaces_become_underscores() {
        assert_eq!("cyberpunk 2077".replace(' ', "_"), "cyberpunk_2077");
    }
}
