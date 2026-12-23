//! El tablero de la pantalla de inicio: qué widgets hay, de qué tamaño y en
//! qué orden. El orden es lo único que se guarda; el sitio de cada uno sale de
//! colocarlos por filas en las columnas que quepan.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Clock,
    Weather,
    Music,
    Friends,
    Mentions,
    Chat,
    Notes,
}

impl Kind {
    pub const ALL: [Kind; 7] = [
        Kind::Clock,
        Kind::Weather,
        Kind::Music,
        Kind::Friends,
        Kind::Mentions,
        Kind::Chat,
        Kind::Notes,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Kind::Clock => "reloj",
            Kind::Weather => "clima",
            Kind::Music => "musica",
            Kind::Friends => "amigos",
            Kind::Mentions => "menciones",
            Kind::Chat => "chat",
            Kind::Notes => "notas",
        }
    }

    pub fn from_key(s: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|k| k.key() == s)
    }

    /// Los tamaños en los que se ve bien.
    pub fn sizes(self) -> &'static [Size] {
        match self {
            Kind::Music | Kind::Friends | Kind::Mentions | Kind::Notes => {
                &[Size::Small, Size::Wide, Size::Large]
            }
            Kind::Clock | Kind::Weather => &[Size::Small, Size::Wide],
            Kind::Chat => &[Size::Wide, Size::Large],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Size {
    #[default]
    Small,
    Wide,
    Large,
}

impl Size {
    /// Columnas y filas que ocupa.
    pub fn cells(self) -> (usize, usize) {
        match self {
            Size::Small => (1, 1),
            Size::Wide => (2, 1),
            Size::Large => (2, 2),
        }
    }

    fn key(self) -> char {
        match self {
            Size::Small => 'p',
            Size::Wide => 'a',
            Size::Large => 'g',
        }
    }

    fn from_key(s: &str) -> Option<Size> {
        match s {
            "p" => Some(Size::Small),
            "a" => Some(Size::Wide),
            "g" => Some(Size::Large),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Widget {
    pub kind: Kind,
    pub size: Size,
}

/// Dónde cae un widget: columna, fila y celdas que ocupa.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Slot {
    pub col: usize,
    pub row: usize,
    pub cols: usize,
    pub rows: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Board {
    pub list: Vec<Widget>,
}

impl Default for Board {
    fn default() -> Board {
        let list = [
            (Kind::Clock, Size::Wide),
            (Kind::Weather, Size::Wide),
            (Kind::Music, Size::Wide),
            (Kind::Mentions, Size::Small),
            (Kind::Friends, Size::Wide),
            (Kind::Chat, Size::Wide),
            (Kind::Notes, Size::Small),
        ]
        .map(|(kind, size)| Widget { kind, size })
        .to_vec();
        Board { list }
    }
}

impl Board {
    /// «reloj:a,clima:p». Lo desconocido y lo repetido se saltan.
    pub fn parse(s: &str) -> Board {
        let mut board = Board { list: Vec::new() };
        for part in s.split(',') {
            let (kind, size) = part.trim().split_once(':').unwrap_or((part.trim(), ""));
            if let Some(kind) = Kind::from_key(kind)
                && board.add(kind)
                && let Some(size) = Size::from_key(size)
                && let Some(w) = board.find(kind)
                && kind.sizes().contains(&size)
            {
                board.list[w].size = size;
            }
        }
        board
    }

    pub fn to_text(&self) -> String {
        let list: Vec<String> = self
            .list
            .iter()
            .map(|w| format!("{}:{}", w.kind.key(), w.size.key()))
            .collect();
        list.join(",")
    }

    pub fn find(&self, kind: Kind) -> Option<usize> {
        self.list.iter().position(|w| w.kind == kind)
    }

    pub fn missing(&self) -> impl Iterator<Item = Kind> + '_ {
        Kind::ALL.into_iter().filter(|k| self.find(*k).is_none())
    }

    /// Uno de cada clase, al final.
    pub fn add(&mut self, kind: Kind) -> bool {
        if self.find(kind).is_some() {
            return false;
        }
        self.list.push(Widget {
            kind,
            size: kind.sizes()[0],
        });
        true
    }

    pub fn remove(&mut self, kind: Kind) -> bool {
        self.find(kind).map(|i| self.list.remove(i)).is_some()
    }

    /// El siguiente tamaño de los suyos; después del mayor, el menor.
    pub fn resize(&mut self, kind: Kind) -> bool {
        let Some(i) = self.find(kind) else {
            return false;
        };
        let sizes = kind.sizes();
        let at = sizes.iter().position(|s| *s == self.list[i].size);
        self.list[i].size = sizes[at.map_or(0, |i| (i + 1) % sizes.len())];
        true
    }

    /// Lo deja en el puesto `to` del orden.
    pub fn shift(&mut self, kind: Kind, to: usize) -> bool {
        let Some(from) = self.find(kind) else {
            return false;
        };
        let to = to.min(self.list.len() - 1);
        if from == to {
            return false;
        }
        let w = self.list.remove(from);
        self.list.insert(to, w);
        true
    }

    /// Coloca por filas, cada uno en el primer hueco donde quepa. Devuelve los
    /// sitios en el mismo orden y las filas que hacen falta.
    pub fn place(&self, columns: usize) -> (Vec<Slot>, usize) {
        let columns = columns.max(1);
        let mut taken: Vec<Vec<bool>> = Vec::new();
        let slots = self
            .list
            .iter()
            .map(|w| {
                let (cols, rows) = w.size.cells();
                let cols = cols.min(columns);
                let mut row = 0;
                loop {
                    while taken.len() < row + rows {
                        taken.push(vec![false; columns]);
                    }
                    let free = (0..=columns - cols).find(|&col| {
                        (row..row + rows).all(|r| (col..col + cols).all(|c| !taken[r][c]))
                    });
                    if let Some(col) = free {
                        for line in &mut taken[row..row + rows] {
                            line[col..col + cols].fill(true);
                        }
                        return Slot {
                            col,
                            row,
                            cols,
                            rows,
                        };
                    }
                    row += 1;
                }
            })
            .collect();
        let used = taken
            .iter()
            .rposition(|line| line.contains(&true))
            .map_or(0, |i| i + 1);
        (slots, used)
    }

    /// Puesto que le toca a `kind` si se suelta con el centro en la celda
    /// (`x`, `y`), con decimales. El más cercano de los demás manda: antes si
    /// se queda a su izquierda o por encima, después si no.
    pub fn target(&self, kind: Kind, x: f32, y: f32, columns: usize) -> Option<usize> {
        let from = self.find(kind)?;
        let mut rest = self.clone();
        rest.list.remove(from);
        let (slots, _) = rest.place(columns);
        let nearest = slots
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let cx = s.col as f32 + s.cols as f32 / 2.;
                let cy = s.row as f32 + s.rows as f32 / 2.;
                // Dentro del widget la distancia es cero en ese eje.
                let dx = ((x - cx).abs() - s.cols as f32 / 2.).max(0.);
                let dy = ((y - cy).abs() - s.rows as f32 / 2.).max(0.);
                (i, dx * dx + dy * dy * 1.5, x < cx)
            })
            .min_by(|a, b| a.1.total_cmp(&b.1));
        Some(nearest.map_or(0, |(i, _, before)| if before { i } else { i + 1 }))
    }
}

/// Columnas que caben, de 2 a 6, con celdas de unos `cell` píxeles.
pub fn columns(width: f32, cell: f32, gap: f32) -> usize {
    (((width + gap) / (cell + gap)) as usize).clamp(2, 6)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn board(s: &str) -> Board {
        Board::parse(s)
    }

    #[test]
    fn text_round_trip_and_rubbish() {
        let b = Board::default();
        assert_eq!(board(&b.to_text()), b);
        assert_eq!(board(""), Board { list: vec![] });
        let b = board("reloj:a, clima ,nada:p,reloj:p,chat:p,musica:z");
        assert_eq!(b.to_text(), "reloj:a,clima:p,chat:a,musica:p");
    }

    #[test]
    fn nothing_overlaps_and_everything_fits() {
        for columns in 1..=6 {
            let mut b = Board::default();
            for kind in Kind::ALL {
                b.resize(kind);
                let (slots, rows) = b.place(columns);
                let mut seen = std::collections::HashSet::new();
                for s in &slots {
                    assert!(s.col + s.cols <= columns && s.row + s.rows <= rows);
                    for c in s.col..s.col + s.cols {
                        for r in s.row..s.row + s.rows {
                            assert!(seen.insert((c, r)), "{columns} {b:?}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn small_ones_fill_the_holes() {
        let (slots, rows) = board("reloj:a,chat:g,notas:p,menciones:p").place(3);
        assert_eq!((slots[1].col, slots[1].row), (0, 1));
        assert_eq!(
            (slots[2].col, slots[2].row),
            (2, 0),
            "el hueco junto al reloj"
        );
        assert_eq!((slots[3].col, slots[3].row), (2, 1));
        assert_eq!(rows, 3);
    }

    #[test]
    fn add_remove_and_resize() {
        let mut b = board("reloj:p");
        assert!(!b.add(Kind::Clock));
        assert!(b.add(Kind::Chat));
        assert_eq!(
            b.list[1].size,
            Size::Wide,
            "el chat no tiene tamaño pequeño"
        );
        b.resize(Kind::Clock);
        assert_eq!(b.list[0].size, Size::Wide);
        b.resize(Kind::Clock);
        assert_eq!(b.list[0].size, Size::Small);
        assert!(b.remove(Kind::Clock) && !b.remove(Kind::Clock));
        assert_eq!(b.missing().count(), 6);
        assert!(!b.resize(Kind::Clock));
    }

    #[test]
    fn dropping_follows_the_nearest_widget() {
        // [reloj][clima][musica][notas]
        let b = board("reloj:p,clima:p,musica:p,notas:p");
        assert_eq!(b.target(Kind::Clock, 3.9, 0.5, 4), Some(3));
        assert_eq!(b.target(Kind::Notes, 0.1, 0.5, 4), Some(0));
        assert_eq!(b.target(Kind::Notes, 1.2, 0.5, 4), Some(1));
        assert_eq!(board("reloj:p").target(Kind::Clock, 5., 5., 4), Some(0));
        assert_eq!(board("").target(Kind::Clock, 0., 0., 4), None);
    }

    #[test]
    fn shift_keeps_the_rest_in_order() {
        let mut b = board("reloj:p,clima:p,musica:p,notas:p");
        assert!(b.shift(Kind::Clock, 2));
        assert_eq!(b.to_text(), "clima:p,musica:p,reloj:p,notas:p");
        assert!(b.shift(Kind::Notes, 0));
        assert_eq!(b.to_text(), "notas:p,clima:p,musica:p,reloj:p");
        assert!(!b.shift(Kind::Clock, 99));
    }

    #[test]
    fn columns_for_the_window() {
        assert_eq!(columns(300., 170., 14.), 2);
        assert_eq!(columns(900., 170., 14.), 4);
        assert_eq!(columns(5000., 170., 14.), 6);
    }
}
