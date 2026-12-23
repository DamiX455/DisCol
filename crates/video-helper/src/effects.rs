//! Configuración por el pipe autenticado, nunca en argumentos ni en disco.
use std::io::{ErrorKind::InvalidData, Read, Result};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Effects {
    pub windows: Vec<(isize, u32)>,
    pub apps: Vec<String>,
    pub zoom: u8,
    pub follow: bool,
    pub instant: bool,
}

impl Default for Effects {
    fn default() -> Self {
        Self {
            windows: vec![],
            apps: vec![],
            zoom: 10,
            follow: true,
            instant: false,
        }
    }
}

impl Effects {
    pub fn private(&self) -> bool {
        !self.windows.is_empty() || !self.apps.is_empty()
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        if self.windows.len() > 40 || self.apps.len() > 40 {
            return Err(InvalidData.into());
        }
        let mut bytes = vec![
            0,
            0,
            self.zoom,
            self.follow as u8,
            self.instant as u8,
            self.windows.len() as u8,
            self.apps.len() as u8,
        ];
        for &(hwnd, pid) in &self.windows {
            bytes.extend((hwnd as i64).to_le_bytes());
            bytes.extend(pid.to_le_bytes());
        }
        for name in &self.apps {
            if name.is_empty() || name.len() > 1024 {
                return Err(InvalidData.into());
            }
            bytes.extend((name.len() as u16).to_le_bytes());
            bytes.extend(name.as_bytes());
        }
        let n = (bytes.len() - 2) as u16;
        bytes[..2].copy_from_slice(&n.to_le_bytes());
        Ok(bytes)
    }

    pub fn decode(mut data: &[u8]) -> Result<Self> {
        fn take<const N: usize>(data: &mut &[u8]) -> Result<[u8; N]> {
            let mut b = [0; N];
            data.read_exact(&mut b)?;
            Ok(b)
        }
        let [zoom, follow, instant, n, m] = take(&mut data)?;
        if !matches!(zoom, 10 | 15..=40) || follow > 1 || instant > 1 || n > 40 || m > 40 {
            return Err(InvalidData.into());
        }
        let mut s = Self {
            zoom,
            follow: follow != 0,
            instant: instant != 0,
            ..Self::default()
        };
        for _ in 0..n {
            let hwnd =
                isize::try_from(i64::from_le_bytes(take(&mut data)?)).map_err(|_| InvalidData)?;
            let pid = u32::from_le_bytes(take(&mut data)?);
            if hwnd == 0 || pid == 0 {
                return Err(InvalidData.into());
            }
            s.windows.push((hwnd, pid));
        }
        for _ in 0..m {
            let len = u16::from_le_bytes(take(&mut data)?) as usize;
            if !(1..=1024).contains(&len) || data.len() < len {
                return Err(InvalidData.into());
            }
            s.apps.push(
                std::str::from_utf8(&data[..len])
                    .map_err(|_| InvalidData)?
                    .to_owned(),
            );
            data = &data[len..];
        }
        if !data.is_empty() {
            return Err(InvalidData.into());
        }
        Ok(s)
    }
}

#[test]
fn effects_require_complete_rules() {
    let s = Effects {
        windows: vec![(-5, 3)],
        apps: vec!["música.exe".into()],
        zoom: 25,
        ..Effects::default()
    };
    let b = s.encode().unwrap();
    assert_eq!(Effects::decode(&b[2..]).unwrap(), s);
    for end in 2..b.len() {
        assert!(Effects::decode(&b[2..end]).is_err());
    }
}
