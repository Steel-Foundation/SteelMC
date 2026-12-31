#[derive(Clone, Copy, Debug, PartialEq)]
pub struct IntRange {
    min: Option<i32>,
    max: Option<i32>,
}

impl IntRange {
    const fn new(min: Option<i32>, max: Option<i32>) -> Self {
        Self { min, max }
    }
    #[cfg(test)]
    const fn exactly(value: i32) -> Self {
        Self {
            min: Some(value),
            max: Some(value),
        }
    }

    const fn matches(self, value: i32) -> bool {
        if let Some(min) = self.min
            && value < min
        {
            return false;
        }
        if let Some(max) = self.max
            && value > max
        {
            return false;
        }
        true
    }
}
