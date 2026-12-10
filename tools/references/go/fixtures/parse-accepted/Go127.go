package go127

import "time"

type Box[T any] struct {
	Value T
}

func (box Box[T]) Map[U any](transform func(T) U) U {
	return transform(box.Value)
}

type Point struct {
	X, Y int
}

type Shape struct {
	Origin Point
}

var origin = Shape{Origin.X: 1, Origin.Y: 2}

type Other[T any] struct{}

type Embeddings struct {
	Box[time.Duration]
	Other[time.Time]
	Length [2]int
}
