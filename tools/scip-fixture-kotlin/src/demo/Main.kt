package demo

fun useCalls(): Int {
    val calculator = Calculator()
    return add(1, 2) + add(3, 4, 5) + calculator.scale(6, 7)
}
